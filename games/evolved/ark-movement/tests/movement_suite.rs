//! Comprehensive unit & integration tests for UE 4.5 / ARK character movement (`ark-movement`).
#![allow(clippy::field_reassign_with_default)]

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

    // View rotation packing bit layout (`CallServerMove` 0x1424d6540 / `ServerMove` 0x1424d9670):
    // low 16 bits = Pitch, high 16 bits = Yaw.
    let rot = Rotator::new(45.0, 180.0, 0.0);
    let packed = rot.to_packed_view();
    assert_eq!(packed & 0xffff, 8192, "low 16 bits must be Pitch (45 deg = 8192)");
    assert_eq!((packed >> 16) & 0xffff, 32768, "high 16 bits must be Yaw (180 deg = 32768)");
    let unpacked = Rotator::from_packed_view(packed);
    assert!((unpacked.pitch - 45.0).abs() < 0.01);
    assert!((unpacked.yaw - 180.0).abs() < 0.01);

    // Additional UCharacterMovementComponent constructor defaults (`0x1424b2700`).
    assert!(cfg.can_slide);
    assert!(cfg.prevent_water_surface_hopping);
    assert_eq!(cfg.ledge_slip_push_velocity, 4000.0);
    assert_eq!(cfg.ledge_slip_velocity_buildup_multiplier, 2.0);
    assert_eq!(cfg.ledge_slip_capsule_radius_multiplier, 0.05);
    assert_eq!(cfg.rotation_rate, Rotator::new(0.0, 360.0, 0.0));
    assert_eq!(cfg.rotation_acceleration, 1000.0);
    assert_eq!(cfg.rotation_braking, 2000.0);
    assert_eq!(cfg.angle_to_start_rotation_braking, 30.0);
    assert_eq!(cfg.swimming_accel_z_multiplier, 2.0);
    assert_eq!(cfg.tamed_swimming_accel_z_multiplier, 2.0);
    assert_eq!(cfg.landed_prevent_requested_move_interval, -1.0);
    assert_eq!(cfg.landed_prevent_requested_move_min_vel, 140.0);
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
fn swept_move_leaves_clearance_without_changing_the_contact() {
    let capsule = CapsuleShape::new(45., 86.);
    let world = AnalyticalWorld::flat_floor(0.);
    let config = MovementConfig::default();
    // Short, normal and long moves exercise both distance clamps.
    for (length, clearance) in [(0.5, 0.1005), (5., 0.505), (20., 1.02)] {
        let start = Vec3::UP * (capsule.half_height + length * 0.5);
        let mut pos = start;
        let delta = Vec3::DOWN * length;
        let result = ark_movement::slide::safe_move_updated_component(
            &mut pos, capsule, delta, true, &config, 0, &mut vec![], &world,
        );
        // UMovementComponent::SafeMoveUpdatedComponent preserves the query endpoints
        // through UPrimitiveComponent::MoveComponentImpl's pullback.
        assert_eq!(result.hit.trace_start, start);
        assert_eq!(result.hit.trace_end, start + delta);
        assert!(result.moved && result.hit.is_valid_blocking_hit());
        assert_eq!(result.hit.location.z, capsule.half_height);
        assert!((pos.z - capsule.half_height - clearance).abs() < 0.0001);
        assert!(world.sweep_capsule(pos, pos + Vec3::UP, capsule).is_none());
    }
}

#[test]
fn swimmer_spends_only_the_remaining_slide_time_on_a_second_face() {
    let hit = HitResult { normal: Vec3::UP, time: 0.75, blocking_hit: true, ..Default::default() };
    for (first, lift) in [
        (Vec3::new(0., 1., 0.), 0.),
        (Vec3::new(0., 0.6, 0.8), 0.),
        (Vec3::UP, 0.1),
    ] {
        let mut slide = Vec3::new(8., 0., 0.);
        two_wall_adjust(
            &mut slide, &hit, first, MovementMode::Swimming,
            &FindFloorResult::default(), &MovementConfig::default(),
        );
        assert_eq!(slide, Vec3::new(2., 0., lift));
    }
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
fn floor_line_fallback_retains_sweep_contact_and_uses_line_support() {
    struct FloorAtLedge {
        penetrating: bool,
        sweep_hit: bool,
        clear_on_retry: bool,
        sweep_calls: std::cell::Cell<u32>,
        line_calls: std::cell::Cell<u32>,
    }
    impl CollisionQuery for FloorAtLedge {
        fn sweep_capsule(&self, start: Vec3, end: Vec3, _capsule: CapsuleShape) -> Option<HitResult> {
            let retry = self.sweep_calls.get() > 0;
            self.sweep_calls.set(self.sweep_calls.get() + 1);
            if !self.sweep_hit || (retry && self.clear_on_retry) {
                return None;
            }
            let time = if self.penetrating { 0.0 } else { 0.5 };
            let location = start + (end - start) * time;
            Some(HitResult {
                blocking_hit: true,
                start_penetrating: self.penetrating,
                time,
                location,
                impact_point: location + Vec3::new(1.0, 0.0, -2.0),
                normal: Vec3::new(1.0, 0.0, 0.0),
                impact_normal: Vec3::new(1.0, 0.0, 0.0),
                base_id: Some(10),
                ..HitResult::default()
            })
        }
        fn line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
            self.line_calls.set(self.line_calls.get() + 1);
            let point = start + (end - start) * 0.75;
            Some(HitResult {
                blocking_hit: true,
                time: 0.75,
                location: point,
                impact_point: point,
                normal: Vec3::UP,
                impact_normal: Vec3::UP,
                base_id: Some(20),
                ..HitResult::default()
            })
        }
        fn overlap_capsule(&self, _point: Vec3, _capsule: CapsuleShape) -> bool {
            false
        }
        fn water_volume_at(&self, _point: Vec3, _capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
            None
        }
    }

    let run = |world: &FloorAtLedge| {
        let mut floor = FindFloorResult::default();
        ark_movement::floor::compute_floor_dist(
            Vec3::new(0.0, 0.0, 100.0),
            20.0,
            20.0,
            &mut floor,
            10.0,
            None,
            CapsuleShape::new(10.0, 20.0),
            &MovementConfig::default(),
            world,
        );
        floor
    };
    for penetrating in [false, true] {
        let world = FloorAtLedge {
            penetrating,
            sweep_hit: true,
            clear_on_retry: false,
            sweep_calls: std::cell::Cell::new(0),
            line_calls: std::cell::Cell::new(0),
        };
        let floor = run(&world);
        let (sweep_time, sweep_z, sweep_dist) = if penetrating { (0.0, 100.0, -9.0) } else { (0.5, 89.5, 9.5) };
        assert_eq!(world.sweep_calls.get(), if penetrating { 2 } else { 1 });
        assert_eq!(world.line_calls.get(), 1);
        assert!(floor.is_walkable_floor() && floor.line_trace);
        assert_eq!(floor.line_dist, 10.0);
        assert_eq!(floor.floor_dist, sweep_dist);
        assert_eq!(floor.hit_result.time, sweep_time);
        assert_eq!(floor.hit_result.location, Vec3::new(0.0, 0.0, sweep_z));
        assert_eq!(floor.hit_result.impact_point, Vec3::new(1.0, 0.0, sweep_z - 2.0));
        assert!(!floor.hit_result.start_penetrating);
        assert_eq!(floor.hit_result.impact_normal, Vec3::UP);
        assert_eq!(floor.hit_result.base_id, Some(20));
    }
    for retry in [false, true] {
        let clear = FloorAtLedge {
            penetrating: retry,
            sweep_hit: retry,
            clear_on_retry: retry,
            sweep_calls: std::cell::Cell::new(0),
            line_calls: std::cell::Cell::new(0),
        };
        let floor = run(&clear);
        assert_eq!(clear.sweep_calls.get(), if retry { 2 } else { 1 });
        assert_eq!(clear.line_calls.get(), 0);
        assert!(!floor.blocking_hit);
        assert_eq!(floor.floor_dist, 20.0);
        assert_eq!(floor.hit_result, HitResult::default());
    }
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
    cfg.is_dino = true;
    cfg.is_awake_wild_dino = true;
    let mut dino = CharacterMovement::new(Vec3::new(0.0, 0.0, 50.0), CapsuleShape::default(), cfg);
    let stuck_rock = StuckWorld { kind: HitActorKind::WorldStatic };

    // Exact `PhysWalking` (`0x1424cac60` lines 17724-17725) order:
    // ResolvePenetration runs BEFORE `BadFloorPenetrationCount += 1`.
    // Ticks 1..=11 see pre-increment counts 0..=10 (none `> 10`), incrementing count to 11.
    for expected in 1..=(BAD_FLOOR_PENETRATION_LIMIT + 1) {
        dino.perform_movement(1.0 / 30.0, &stuck_rock);
        assert_eq!(dino.bad_floor_penetration_count, expected);
        assert!(!dino.events.iter().any(|e| matches!(e, MovementEvent::BadFloorPenetrationDestroy { .. })));
    }
    // Tick 12: ResolvePenetration sees count == 11 (> 10) -> emits BadFloorPenetrationDestroy.
    dino.perform_movement(1.0 / 30.0, &stuck_rock);
    assert_eq!(dino.bad_floor_penetration_count, 12);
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
    let mut wader = cm.clone();
    wader.capsule = CapsuleShape::new(45., 86.);
    wader.config.water_submerged_depth_threshold = 0.8;
    wader.location.z = -51.;
    assert!(!wader.check_enter_water(&world));
    wader.location.z = -52.;
    assert!(wader.check_enter_water(&world));
    let wet = wader.location;
    // FindWaterLine (0x1424c4e30) raycasts the brush, not the submerged-depth plane.
    let dry = Vec3::new(0.0, 0.0, 1.0);
    assert!((wader.find_water_line(wet, dry, &world).z + 0.1).abs() < 0.001);
    wader.location = dry;
    assert!((wader.find_water_line(wet, dry, &world).z - 0.1).abs() < 0.001);
    let above = Vec3::new(0.0, 0.0, 2.0);
    assert_eq!(wader.find_water_line(dry, above, &world), above);
    cm.set_movement_mode(MovementMode::Falling, 0, &world);

    let mut entered = false;
    for _ in 0..60 {
        cm.perform_movement(1.0 / 30.0, &world);
        cm.update_swimming_state(&world);
        if cm.events.iter().any(|e| matches!(e, MovementEvent::EnteredWater { .. })) {
            entered = true;
            break;
        }
    }
    assert!(entered);
    assert_eq!(cm.movement_mode, MovementMode::Swimming);

    // With default `bPreventWaterSurfaceHopping = true` (`0x1424b2700`), swimming straight up in
    // open water keeps the swimmer smoothly at the surface instead of hopping out.
    for _ in 0..45 {
        cm.prepare_input_acceleration(Vec3::new(0.0, 0.0, 2048.0));
        cm.perform_movement(1.0 / 30.0, &world);
        cm.update_swimming_state(&world);
    }
    assert_eq!(cm.movement_mode, MovementMode::Swimming);
    assert!(cm.location.z <= 2.0, "surface hopping prevention should keep swimmer at surface: {:?}", cm.location);

    // Breaking the surface away from a ledge does not launch the swimmer. Stock `Swim`
    // (`0x1424c4210`) returns before moving when hopping is allowed and the delta has no XY, so
    // the swimmer needs some forward input to reach the surface.
    cm.config.prevent_water_surface_hopping = false;
    cm.rotation = Rotator::new(30., 0., 0.);
    let mut exited = false;
    for _ in 0..90 {
        cm.prepare_input_acceleration(Vec3::new(512.0, 0.0, 2048.0));
        cm.perform_movement(1.0 / 30.0, &world);
        cm.update_swimming_state(&world);
        if cm.events.iter().any(|e| matches!(e, MovementEvent::ExitedWater { .. })) {
            exited = true;
            break;
        }
    }
    assert!(exited);
    assert_eq!(cm.movement_mode, MovementMode::Falling);
    assert!(cm.velocity.z > 0.0 && cm.velocity.z < cm.config.out_of_water_z);

    // Prevent exiting water reverts move and keeps aquatic dino inside water volume.
    let mut aquatic_cfg = MovementConfig::default();
    aquatic_cfg.prevent_exiting_water = true;
    aquatic_cfg.prevent_water_surface_hopping = false;
    let mut mega = CharacterMovement::new(Vec3::new(0.0, 0.0, -20.0), capsule, aquatic_cfg);
    mega.set_movement_mode(MovementMode::Swimming, 0, &world);
    for _ in 0..40 {
        mega.prepare_input_acceleration(Vec3::new(0.0, 0.0, 2048.0));
        mega.perform_movement(1.0 / 30.0, &world);
    }
    assert_eq!(mega.movement_mode, MovementMode::Swimming);
    assert!(mega.immersion_depth(&world) > 0.0, "aquatic dino must stay in water: {:?}", mega.location);
}

#[test]
fn flying_and_wild_dino_nav_walking() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::flat_floor(0.0);
    world.navmesh_z = Some(0.0);

    // Flying mode: accelerates in 3D, stops immediately under CheatFlying with zero accel.
    let mut fly = CharacterMovement::new(Vec3::new(0.0, 0.0, 500.0), capsule, MovementConfig::default());
    fly.set_movement_mode(MovementMode::Flying, 0, &world);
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
    dino.set_movement_mode(MovementMode::NavWalking, 0, &world);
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
fn same_world_tick_can_replace_a_correction_but_next_tick_obeys_update_delay() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let start = Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST);
    let mut server = CharacterMovement::new(start, capsule, MovementConfig::default());
    let mut data = ServerPredictionData::default();
    let config = NetworkConfig {
        move_rep_size: 100.0,
        current_net_speed: 1000.0,
        ..NetworkConfig::default()
    };
    let mut submit = |timestamp, world_time, location| {
        let result = server.server_move(
            ServerMoveInput {
                timestamp,
                in_accel: Vec3::ZERO,
                client_loc: location,
                compressed_flags: CompressedFlags::NONE,
                client_roll: 0,
                view: 0,
                client_movement_base: None,
                client_base_bone_name: ark_movement::BoneName::NONE,
                client_movement_mode: 1,
            },
            &ark_movement::ServerMoveContext::player(world_time, world_time),
            &mut data,
            &config,
            &world,
        );
        (result, data.pending_adjustment)
    };
    let far = start + Vec3::new(100.0, 0.0, 0.0);
    assert!(matches!(submit(0.01, 5.0, far).0, ReconcileOutcome::Corrected { .. }));
    // ServerMoveHandleClientError (0x1424d9e20) acks by setting bAckGoodMove and TimeStamp.
    let ack = submit(0.02, 5.0, start).1;
    assert!(ack.ack_good_move && ack.time_stamp == 0.02);
    let (delayed, pending) = submit(0.03, 5.01, far);
    assert!(matches!(delayed, ReconcileOutcome::SimulatedNoCheck { .. }));
    assert_eq!(pending, ack);
    assert!(matches!(submit(0.04, 5.2, far).0, ReconcileOutcome::Corrected { .. }));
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
                client_base_bone_name: ark_movement::BoneName::NONE,
                client_movement_mode: client.movement_mode.pack_network(0),
            },
            &ark_movement::ServerMoveContext::player(now, now),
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
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: client.movement_mode.pack_network(0),
        },
        &ark_movement::ServerMoveContext::player(ts_ok as f64, ts_ok as f64),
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
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: client.movement_mode.pack_network(0),
        },
        &ark_movement::ServerMoveContext::player(ts_bad as f64, ts_bad as f64),
        &mut server_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(
        res_over,
        ReconcileOutcome::Corrected {
            adjustment: ClientAdjustment { ack_good_move: false, .. },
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
        &ark_movement::ServerMoveContext::player(ts_old as f64, ts_old as f64),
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
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        Rotator::new(0.0, 10.0, 0.0),
        &ark_movement::ServerMoveContext::player(dt as f64, dt as f64),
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
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        Rotator::new(0.0, 10.0, 0.0),
        &ark_movement::ServerMoveContext::player((2.0 * dt) as f64, (2.0 * dt) as f64),
        &mut dino_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(r_dino_bad, ReconcileOutcome::Corrected { .. }));

    // 5. Anti-speedhack triggers once client advances clock >= 2.0 s ahead of server wall time.
    // At 2x clock (client_dt=0.1, server_dt=0.05), net margin gain is (0.05 - 0.01) = 0.04/step,
    // crossing TIMESTAMP_SPEEDHACK_TRIGGER (2.0) at step 50.
    let mut sh_data = ServerPredictionData::default();
    let sh_ctx = |now| ServerMoveContext::player(now, now);
    assert!(server.process_client_timestamp(1.0, &sh_ctx(1.0), &mut sh_data, &net_cfg, &world));
    sh_data.current_client_timestamp = 1.0;
    let mut tripped = false;
    for step in 1..=60 {
        let client_ts = 1.0 + step as f32 * 0.1; // 2x real time!
        let server_now = 1.0 + step as f64 * 0.05;
        if !server.process_client_timestamp(client_ts, &sh_ctx(server_now), &mut sh_data, &net_cfg, &world) {
            tripped = true;
            assert!(sh_data.speed_hack_detected);
            assert!((49..=52).contains(&step), "expected trip near step 50, tripped at {step}");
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

#[test]
fn calc_velocity_brakes_against_max_input_speed_and_falling_lateral_clamps_to_air_control() {
    // 1. CalcVelocity checks IsExceedingMaxSpeed against MaxInputSpeed (not MaxSpeed):
    //    moving at 600 cm/s while giving 50% analog input (MaxInputSpeed = 300) must brake down.
    let cfg = MovementConfig::default();
    let mut vel = Vec3::new(600.0, 0.0, 0.0);
    let mut accel = Vec3::new(1024.0, 0.0, 0.0);
    let mut analog = 0.5_f32;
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
    assert!(vel.x < 500.0, "must brake down toward MaxInputSpeed=300, got {}", vel.x);

    // 2. GetFallingLateralAcceleration (`0x1424c5430`) clamps to MaxAccel * AirControl (2048 * 0.05 = 102.4),
    //    so partial 50 cm/s^2 input stays 50 (not 50 * 0.05 = 2.5) while 2048 clamps to 102.4.
    let partial = ark_movement::velocity::falling_lateral_acceleration(
        Vec3::new(50.0, 0.0, 0.0),
        Vec3::new(100.0, 0.0, 0.0),
        1.0 / 30.0,
        &cfg,
        None,
    );
    assert!((partial.x - 50.0).abs() < 1e-4, "partial air input should not be pre-scaled: {:?}", partial);

    let full = ark_movement::velocity::falling_lateral_acceleration(
        Vec3::new(2048.0, 0.0, 0.0),
        Vec3::new(100.0, 0.0, 0.0),
        1.0 / 30.0,
        &cfg,
        None,
    );
    assert!((full.x - 102.4).abs() < 1e-3, "full air input must clamp to 102.4: {:?}", full);
}

#[test]
fn add_impulse_and_apply_accumulated_forces_match_ark_rules() {
    let world = AnalyticalWorld::default();
    let mut cfg = MovementConfig::default();
    cfg.max_impulse_velocity_z = 500.0;
    cfg.max_impulse_velocity_magnitude = 600.0;
    cfg.minimum_impulse_to_apply = 30.0;

    let mut cm = CharacterMovement::new(Vec3::new(0.0, 0.0, 100.0), CapsuleShape::default(), cfg);
    cm.velocity = Vec3::new(0.0, 0.0, 480.0);

    // Combined vel.z + delta.z exceeds 500 -> clamped delta.z = 20, which is <= min 30 -> rejected!
    cm.add_impulse(Vec3::new(0.0, 0.0, 100.0), true);
    assert_eq!(cm.pending_impulse_to_apply, Vec3::ZERO);

    // Combined Z + X impulse: Z clamped to 20, X stays 200 -> |delta| > 30 -> accepted!
    cm.add_impulse(Vec3::new(200.0, 0.0, 100.0), true);
    assert!((cm.pending_impulse_to_apply.z - 20.0).abs() < 1e-3);
    assert!(cm.pending_impulse_to_apply.x > 150.0);

    // Nearly-zero impulse clears pending impulse (`UShooterCharacterMovement::AddImpulse` 0x140bb8b60).
    cm.add_impulse(Vec3::new(1e-6, 0.0, 0.0), true);
    assert_eq!(cm.pending_impulse_to_apply, Vec3::ZERO);

    // Flying + velocity_change bypasses Z/magnitude/min clamping.
    cm.set_movement_mode(MovementMode::Flying, 0, &world);
    cm.velocity = Vec3::ZERO;
    cm.add_impulse(Vec3::new(0.0, 0.0, 15.0), true);
    assert_eq!(cm.pending_impulse_to_apply, Vec3::new(0.0, 0.0, 15.0));

    // ApplyAccumulatedForces transitions unconditionally from Walking to Falling on any non-zero Z impulse.
    cm.set_movement_mode(MovementMode::Walking, 0, &world);
    cm.pending_impulse_to_apply = Vec3::new(0.0, 0.0, 1.0); // tiny Z < gravity*dt!
    cm.apply_accumulated_forces(1.0 / 30.0, &world);
    assert_eq!(cm.movement_mode, MovementMode::Falling);
    assert_eq!(cm.velocity.z, 1.0);

    // `bPreventAddingImpulse` clears pending and rejects new impulses.
    cm.config.prevent_adding_impulse = true;
    cm.pending_impulse_to_apply = Vec3::new(100.0, 0.0, 0.0);
    cm.add_impulse(Vec3::new(200.0, 0.0, 0.0), true);
    assert_eq!(cm.pending_impulse_to_apply, Vec3::ZERO);
}

#[test]
fn get_ledge_move_returns_nonzero_perpendicular_slide_and_step_up_rejects_unwalkable_top() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::default();
    // Ledge along X = 0..100, Y = -500..500, Z = 0..500; walking +X toward edge at X = 95.
    world.add_aabb(Vec3::new(-200.0, -500.0, 0.0), Vec3::new(100.0, 500.0, 500.0));
    let cm = CharacterMovement::new(
        Vec3::new(90.0, 0.0, 500.0 + capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    let ledge_move = cm.get_ledge_move(cm.location, Vec3::new(20.0, 0.0, 0.0), Vec3::DOWN, &world);
    assert!(
        ledge_move.size_2d() > 19.0 && ledge_move.x.abs() < 1e-4,
        "GetLedgeMove must return perpendicular slide along ledge, got {ledge_move:?}"
    );

    // StepUp must reject stepping UP onto an unwalkable steep surface.
    let mut steep_top_world = AnalyticalWorld::flat_floor(0.0);
    steep_top_world.primitives.push(Primitive::Aabb {
        min: Vec3::new(80.0, -200.0, 0.0),
        max: Vec3::new(300.0, 200.0, 30.0),
        actor_kind: HitActorKind::WorldStatic,
        base_id: None,
        walkable_slope: WalkableSlopeBehavior::Unwalkable,
        can_step_up: true,
    });
    let mut walker = CharacterMovement::new(
        Vec3::new(30.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    let hit = HitResult {
        blocking_hit: true,
        location: walker.location,
        impact_point: Vec3::new(80.0, 0.0, 15.0),
        normal: Vec3::new(-1.0, 0.0, 0.0),
        impact_normal: Vec3::new(-1.0, 0.0, 0.0),
        can_character_step_up: true,
        ..HitResult::default()
    };
    assert!(!walker.step_up(Vec3::DOWN, Vec3::new(25.0, 0.0, 0.0), &hit, None, &steep_top_world));
}

#[test]
fn instanced_mesh_walkable_floor_z_override_replaces_actor_threshold() {
    let cfg = MovementConfig {
        walkable_floor_z: 0.64278764,
        ..MovementConfig::default()
    };
    let steep = HitResult {
        blocking_hit: true,
        impact_normal: Vec3::new(0.716, -0.298, 0.631),
        walkable_slope: WalkableSlopeBehavior::Default,
        ..HitResult::default()
    };
    assert!(!ark_movement::floor::is_walkable_with_volume_z(&steep, &cfg, None));

    let lower_override = HitResult {
        walkable_slope: WalkableSlopeBehavior::Override(0.4),
        ..steep
    };
    assert!(ark_movement::floor::is_walkable_with_volume_z(&lower_override, &cfg, None));

    let higher_override = HitResult {
        walkable_slope: WalkableSlopeBehavior::Override(0.9),
        ..steep
    };
    assert!(!ark_movement::floor::is_walkable_with_volume_z(&higher_override, &cfg, None));

    let unwalkable_override = HitResult {
        impact_normal: Vec3::UP,
        walkable_slope: WalkableSlopeBehavior::Override(2.0),
        ..steep
    };
    assert!(!ark_movement::floor::is_walkable_with_volume_z(&unwalkable_override, &cfg, Some(0.5)));
}

#[test]
fn ladder_and_climbing_custom_movement_modes() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();

    // 1. Ladder mode (`CUSTOM_MOVE_LADDER = 0`): forward input climbs +Z, XY velocity forced 0.
    let mut climber = CharacterMovement::new(Vec3::new(0.0, 0.0, 200.0), capsule, MovementConfig::default());
    climber.set_movement_mode(MovementMode::Custom, CUSTOM_MOVE_LADDER, &world);
    assert!(climber.is_using_ladder_physics());
    let start_z = climber.location.z;
    for _ in 0..20 {
        climber.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        climber.perform_movement(1.0 / 30.0, &world);
    }
    assert!(climber.location.z > start_z + 50.0, "ladder should climb upward: {:?}", climber.location);
    assert_eq!(climber.velocity.x, 0.0);
    assert_eq!(climber.velocity.y, 0.0);

    // 2. Climbing pick mode (`CUSTOM_MOVE_CLIMBING = 1`): moves to climbing_target_position/rotation.
    climber.set_movement_mode(MovementMode::Custom, CUSTOM_MOVE_CLIMBING, &world);
    let target_pos = Vec3::new(25.0, 10.0, 320.0);
    let target_rot = Rotator::new(15.0, 90.0, 0.0);
    climber.set_climbing_target(target_pos, target_rot);
    climber.perform_movement(1.0 / 30.0, &world);
    assert!((climber.location - target_pos).size() < 1e-3);
    assert_eq!(climber.rotation, target_rot);
}

#[test]
fn dino_turning_physics_rotation_and_acceleration_follows_rotation() {
    let mut cfg = MovementConfig::default();
    cfg.orient_rotation_to_movement = true;
    cfg.use_rotation_acceleration = true;
    cfg.rotation_rate = Rotator::new(0.0, 180.0, 0.0);
    cfg.rotation_acceleration = 600.0;
    cfg.rotation_braking = 1200.0;
    cfg.angle_to_start_rotation_braking = 30.0;
    cfg.acceleration_follows_rotation = true;
    cfg.acceleration_follows_rotation_min_dot = 0.5;

    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let mut dino = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        cfg,
    );

    // Target 90 degrees left (+Y): with rotation acceleration, yaw smoothly accelerates and brakes onto 90 deg.
    dino.acceleration = Vec3::new(0.0, 2048.0, 0.0);
    for _ in 0..45 {
        dino.physics_rotation(1.0 / 30.0, Rotator::ZERO);
    }
    assert!(
        Rotator::normalize_axis(dino.rotation.yaw - 90.0).abs() < 2.0,
        "expected yaw near 90 deg, got {}",
        dino.rotation.yaw
    );

    // With `bAccelerationFollowsRotation` + min_dot = 0.5: requesting perpendicular move produces 0 accel.
    dino.rotation = Rotator::new(0.0, 0.0, 0.0);
    dino.acceleration = Vec3::ZERO;
    dino.velocity = Vec3::ZERO;
    dino.request_direct_move(Vec3::new(0.0, 600.0, 0.0), false);
    dino.perform_movement(1.0 / 30.0, &world);
    assert!(dino.velocity.size() < 1.0, "dino must turn before accelerating: {:?}", dino.velocity);

    // Aligned request accelerates along forward direction.
    dino.request_direct_move(Vec3::new(600.0, 0.0, 0.0), false);
    dino.perform_movement(1.0 / 30.0, &world);
    assert!(dino.velocity.x > 20.0, "aligned dino should accelerate forward: {:?}", dino.velocity);
}

#[test]
fn water_walking_water_base_only_and_check_water_jump() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::flat_floor(-500.0);
    world.add_water(Vec3::new(-500.0, -500.0, -500.0), Vec3::new(500.0, 500.0, 0.0), 0.3);

    // 1. `bAllowWaterWalking` + `bWaterBaseOnly`: water surface acts as walkable floor; rock does not.
    let mut cfg = MovementConfig::default();
    cfg.allow_water_walking = true;
    cfg.water_base_only = true;
    let rock_hit = HitResult {
        blocking_hit: true,
        normal: Vec3::UP,
        impact_normal: Vec3::UP,
        actor_kind: HitActorKind::WorldStatic,
        ..HitResult::default()
    };
    assert!(!is_walkable(&rock_hit, &cfg));
    let water_hit = HitResult { actor_kind: HitActorKind::WaterSurface, ..rock_hit };
    assert!(is_walkable(&water_hit, &cfg));

    let mut floor = FindFloorResult::default();
    ark_movement::floor::find_floor(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        &mut floor,
        false,
        None,
        capsule,
        MovementMode::Walking,
        &cfg,
        &world,
    );
    assert!(floor.is_walkable_floor());
    assert_eq!(floor.hit_result.actor_kind, HitActorKind::WaterSurface);

    // FloorSweepTest (0x140bc20e0) copies network time only when it accepts a water hit.
    let mut water_walker = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        cfg,
    );
    water_walker.last_water_walking_network_time = 1.0;
    water_walker.set_movement_mode(MovementMode::Falling, 0, &world);
    assert_eq!(water_walker.last_water_walking_network_time, 1.0);
    water_walker.set_movement_mode(MovementMode::Walking, 0, &world);
    assert_eq!(water_walker.current_floor.hit_result.actor_kind, HitActorKind::WaterSurface);
    assert_eq!(water_walker.last_water_walking_network_time, 0.0);

    // 2. `CheckWaterJump` detects a low shoreline ledge and `DoWaterJump` launches cleanly.
    world.add_aabb(Vec3::new(45.0, -100.0, -200.0), Vec3::new(200.0, 100.0, 20.0));
    let mut swimmer = CharacterMovement::new(Vec3::new(0.0, 0.0, -10.0), capsule, MovementConfig::default());
    swimmer.set_movement_mode(MovementMode::Swimming, 0, &world);
    assert!(swimmer.check_water_jump(Vec3::FORWARD, &world).is_some());
    for (pitch, should_jump) in [(11.25, false), (30., true), (350., false)] {
        let mut crossing = swimmer.clone();
        crossing.config.prevent_water_surface_hopping = false;
        crossing.location.z = -0.5;
        crossing.velocity = Vec3::new(10., 0., 100.);
        crossing.rotation = Rotator::new(pitch, 0., 0.);
        crossing.prepare_input_acceleration(Vec3::new(100., 0., 100.));
        crossing.perform_movement(0.01, &world);
        assert_eq!(crossing.movement_mode, MovementMode::Falling);
        assert_eq!(crossing.velocity.z > 400., should_jump, "pitch {pitch}");
    }
    swimmer.velocity = Vec3::new(150.0, 50.0, 10.0);
    // UShooterCharacterMovement::DoWaterJump (0x140bb8310) fires OnJumped
    // for a volume-change jump and applies velocity only with bit zero set.
    let original_velocity = swimmer.velocity;
    swimmer.do_water_jump(Vec3::FORWARD, 0, &world);
    assert_eq!(swimmer.velocity, original_velocity);
    assert_eq!(swimmer.movement_mode, MovementMode::Swimming);
    assert!(swimmer.events.contains(&MovementEvent::WaterJumped));
    swimmer.do_water_jump(Vec3::FORWARD, 3, &world);
    assert_eq!(swimmer.movement_mode, MovementMode::Falling);
    assert_eq!(swimmer.velocity.x, 0.0);
    assert_eq!(swimmer.velocity.y, 0.0);
    assert_eq!(swimmer.velocity.z, swimmer.config.out_of_water_z * 1.5);
}

#[test]
fn slide_along_surface_can_slide_and_ceiling_horizontalization() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let mut loc = Vec3::new(0.0, 0.0, capsule.half_height + 1.0);
    let mut events = Vec::new();
    let mut floor = FindFloorResult::default();
    floor.blocking_hit = true;
    floor.walkable_floor = true;
    floor.floor_dist = 1.0;
    floor.hit_result.normal = Vec3::UP;

    // `bCanSlide = false` returns 0.0 immediately without moving.
    let mut no_slide_cfg = MovementConfig::default();
    no_slide_cfg.can_slide = false;
    let mut hit = HitResult {
        blocking_hit: true,
        normal: Vec3::new(-0.707, 0.0, -0.707),
        impact_normal: Vec3::new(-0.707, 0.0, -0.707),
        ..HitResult::default()
    };
    let applied = ark_movement::slide::slide_along_surface(
        &mut loc,
        capsule,
        Vec3::new(10.0, 10.0, 0.0),
        1.0,
        hit.normal,
        &mut hit,
        MovementMode::Walking,
        &floor,
        &no_slide_cfg,
        0,
        &mut events,
        &world,
    );
    assert_eq!(applied, 0.0);
    assert_eq!(loc.y, 0.0);

    // With `bCanSlide = true`, ceiling hit near floor projects normal to 2D and slides along +Y without pushing down.
    let start_z = loc.z;
    let applied2 = ark_movement::slide::slide_along_surface(
        &mut loc,
        capsule,
        Vec3::new(10.0, 10.0, 0.0),
        1.0,
        Vec3::new(-0.707, 0.0, -0.707),
        &mut hit,
        MovementMode::Walking,
        &floor,
        &MovementConfig::default(),
        0,
        &mut events,
        &world,
    );
    assert!(applied2 > 0.0);
    assert!(loc.y > 5.0);
    assert!((loc.z - start_z).abs() < 1e-3, "ceiling hit must not push character down: z={}", loc.z);
}

#[test]
fn server_move_dynamic_base_burst_spike_and_dino_yaw_only_check() {
    let mut world = AnalyticalWorld::flat_floor(0.0);
    let base_id: BaseId = 77;
    let base_tf = BaseTransform {
        location: Vec3::new(1000.0, 2000.0, 0.0),
        rotation: Quat::from_yaw_degrees(90.0),
        is_dynamic: true,
        ..Default::default()
    };
    world.bases.push((base_id, base_tf));

    let capsule = CapsuleShape::default();
    let start_pos = Vec3::new(1000.0, 2000.0, capsule.half_height + AVG_FLOOR_DIST);
    let mut srv = CharacterMovement::new(start_pos, capsule, MovementConfig::default());
    srv.movement_base = Some(base_id);
    let mut data = ServerPredictionData::default();
    let net_cfg = NetworkConfig::default();

    // 1. Dynamic base ClientLoc is stored from capsule bottom (`z - half_height`), so `z = AVG_FLOOR_DIST`
    //    matches server `start_pos` with zero error!
    let client_rel_loc = Vec3::new(0.0, 0.0, AVG_FLOOR_DIST);
    let out = srv.server_move(
        ServerMoveInput {
            timestamp: 1.0 / 30.0,
            in_accel: Vec3::ZERO,
            client_loc: client_rel_loc,
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: Some(base_id),
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        &ark_movement::ServerMoveContext::player(1.0 / 30.0, 1.0 / 30.0),
        &mut data,
        &net_cfg,
        &world,
    );
    match out {
        ReconcileOutcome::Accepted { error_squared, .. } => {
            assert!(error_squared < 0.05, "dynamic base foot-offset should match: err_sq={error_squared}");
        }
        other => panic!("expected Accepted on dynamic base, got {other:?}"),
    }

    // 2. Burst-spike detection (`server_delta > 2.0` -> `bBurstSpikeDetected` for 0.25 s skips MoveAutonomous).
    let loc_before_spike = srv.location;
    let spike_out = srv.server_move(
        ServerMoveInput {
            timestamp: 2.0 / 30.0,
            in_accel: Vec3::new(2048.0, 0.0, 0.0),
            client_loc: client_rel_loc + Vec3::new(999.0, 0.0, 0.0),
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: Some(base_id),
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        // > 2.0 s server stall
        &ark_movement::ServerMoveContext::player(3.0, 3.0),
        &mut data,
        &net_cfg,
        &world,
    );
    assert!(data.burst_spike_detected);
    assert!(matches!(spike_out, ReconcileOutcome::SimulatedNoCheck { .. }));
    assert_eq!(srv.location, loc_before_spike);

    // 3. Dino rotation check is YAW ONLY (`0x1424d86f0`): huge pitch/roll diff with yaw diff <= 15 deg passes!
    let mut dino = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    let mut dino_data = ServerPredictionData::default();
    let dino_ok = dino.server_move_dino(
        ServerMoveInput {
            timestamp: 1.0 / 30.0,
            in_accel: Vec3::ZERO,
            client_loc: dino.location,
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: None,
            client_base_bone_name: ark_movement::BoneName::NONE,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        Rotator::new(60.0, 5.0, 45.0),
        &ark_movement::ServerMoveContext::player(1.0 / 30.0, 1.0 / 30.0),
        &mut dino_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(dino_ok, ReconcileOutcome::Accepted { .. }));
}

#[test]
fn primal_status_speed_modifiers_dragging_cap_and_jump_modifier() {
    let mut cfg = MovementConfig::default();
    cfg.is_dragging_character = true;
    cfg.max_drag_movement_speed = 150.0;
    cfg.character_speed_multiplier = 1.2;
    cfg.max_speed_multiplier = 1.5;
    cfg.character_jump_z_modifier = 1.25;
    cfg.extra_max_acceleration_modifier = 0.5;

    let cm = CharacterMovement::new(Vec3::ZERO, CapsuleShape::default(), cfg);
    // Dragging caps base (600 -> 150) BEFORE character & movement multipliers.
    assert!((cm.get_max_speed() - (150.0 * 1.2 * 1.5)).abs() < 1e-3);
    assert!((cm.get_jump_z_velocity() - (420.0 * 1.25)).abs() < 1e-3);
    assert!((cm.get_max_acceleration() - 1024.0).abs() < 1e-3);
    assert!((MovementConfig::scale_baby_speed(600.0, 0.25, 0.5) - 375.0).abs() < 1e-3);

    let mut mods = PrimalSpeedModifiers::default();
    mods.status.speed_stat_bonus = 0.2;
    mods.status.is_winded = true;
    mods.status.winded_speed_modifier = 0.5;
    assert!((mods.compute(MovementMode::Walking) - 0.6).abs() < 1e-4);

    mods.is_immobilized = true;
    assert_eq!(mods.compute(MovementMode::Walking), 0.0);
}

#[test]
fn slip_off_ledges_start_swimming_plunge_boost_and_update_delay_bounds() {
    // 1. ARK `bSlipOffLedges` (`0x1424d0670` + `0x1424cac60`): standing on a precarious edge
    //    sets `should_slide = true` and ramps ledge-slip velocity to push the character off.
    let capsule = CapsuleShape::default();
    let mut edge_world = AnalyticalWorld::default();
    edge_world.add_aabb(Vec3::new(-200.0, -200.0, 0.0), Vec3::new(0.0, 200.0, 500.0));
    let mut slip_cfg = MovementConfig::default();
    slip_cfg.slip_off_ledges = true;
    let mut slipper = CharacterMovement::new(
        Vec3::new(35.0, 0.0, 500.0 + capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        slip_cfg,
    );
    let mut floor = FindFloorResult::default();
    ark_movement::floor::find_floor(
        slipper.location,
        &mut floor,
        false,
        None,
        capsule,
        MovementMode::Walking,
        &slipper.config,
        &edge_world,
    );
    assert!(floor.is_walkable_floor());
    assert!(floor.should_slide, "precarious ledge edge must set should_slide=true");
    slipper.current_floor = floor;
    // The constructor sets `LastStepUpTime = 1000.0` (`0x1424b2700`); PhysWalking only slips
    // once more than 0.33 s of world time has passed since it, so run this past that point.
    slipper.world_time_secs = 2000.0;
    slipper.perform_movement(1.0 / 30.0, &edge_world);
    assert!(slipper.location.x > 35.0, "ledge slip should push character outward (+X): {:?}", slipper.location);

    // 2. `StartSwimming` plunge boost (`0x1424c3c50`): gentle downward entry (`-160 < vz < 0`)
    //    boosts `vz = -80.0 - 0.7 * speed_2d`.
    let mut water_world = AnalyticalWorld::flat_floor(-1000.0);
    water_world.add_water(Vec3::new(-500.0, -500.0, -1000.0), Vec3::new(500.0, 500.0, 0.0), 0.3);
    let mut diver = CharacterMovement::new(Vec3::new(0.0, 0.0, -20.0), capsule, MovementConfig::default());
    // StartSwimming (0x1424c3c50) runs after the mode change and requires a simulation tick.
    diver.set_movement_mode(MovementMode::Swimming, 0, &water_world);
    diver.just_teleported = true;
    diver.velocity = Vec3::new(100.0, 0.0, -50.0);
    diver.start_swimming(diver.location, diver.velocity, 0.01, 0.0, 0, &water_world);
    assert_eq!(diver.movement_mode, MovementMode::Swimming);
    // -80.0 - 0.7 * 100.0 = -150.0
    assert!((diver.velocity.z - (-150.0)).abs() < 1e-3, "expected plunge boost -150.0, got {}", diver.velocity.z);

    // 3. `AGameNetworkManager::WithinUpdateDelayBounds` (`0x1425432a0`).
    let mut net_cfg = NetworkConfig::default();
    net_cfg.move_rep_size = 64.0;
    net_cfg.current_net_speed = 640.0; // min interval = 0.1 s
    assert!(within_update_delay_bounds(10.05, 10.0, &net_cfg));
    assert!(!within_update_delay_bounds(10.15, 10.0, &net_cfg));
}
