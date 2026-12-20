//! Trace-comparison harness against stock UE 4.5 / ARK server movement formulas
//! (30 Hz, 60 Hz, 120 Hz, and sub-stepped 10 Hz) plus deterministic fuzz/property tests.
#![allow(clippy::field_reassign_with_default)]

use ark_movement::velocity::{
    CalcVelocityInput, apply_velocity_braking, calc_velocity, get_simulation_time_step,
    new_fall_velocity,
};
use ark_movement::*;

/// Independent reference implementation of stock UE 4.5 `UCharacterMovementComponent`
/// scalar equations transcribed straight from the `ShooterGameServer.pdb` disassembly
/// (`0x024be1e0`, `0x024bf880`, `0x024bca00`, `0x024c5760`) to cross-check bit-for-bit parity.
mod stock_ue45_ref {
    use ark_movement::{
        BRAKE_TO_STOP_VELOCITY_SQ, BRAKING_SUBSTEP_TIME, KINDA_SMALL_NUMBER, MIN_TICK_TIME,
        SMALL_NUMBER, Vec3,
    };

    pub fn braking_1d(mut v: f32, dt_total: f32, friction: f32, braking_decel: f32) -> f32 {
        if v == 0.0 || dt_total < MIN_TICK_TIME {
            return v;
        }
        let f = friction.max(0.0);
        let b = braking_decel.max(0.0);
        if f == 0.0 && b == 0.0 {
            return v;
        }
        let old_v = v;
        let rev = if b == 0.0 || v * v < SMALL_NUMBER {
            0.0
        } else {
            (v * (1.0 / (v * v).sqrt())) * (-b)
        };
        let mut rem = dt_total;
        let neg2f = f * -2.0;
        while rem >= MIN_TICK_TIME {
            let dt = if rem > BRAKING_SUBSTEP_TIME && f != 0.0 {
                (rem * 0.5).min(BRAKING_SUBSTEP_TIME)
            } else {
                rem
            };
            rem -= dt;
            v = (rev + neg2f * v) * dt + v;
            if old_v * v <= 0.0 {
                return 0.0;
            }
        }
        let sq = v * v;
        if sq <= KINDA_SMALL_NUMBER || (b != 0.0 && sq <= BRAKE_TO_STOP_VELOCITY_SQ) {
            return 0.0;
        }
        v
    }

    pub fn fall_step_z(
        mut z: f32,
        mut vz: f32,
        dt_total: f32,
        gravity_z: f32,
        terminal_vel: f32,
        max_step: f32,
        max_iters: i32,
    ) -> (f32, f32) {
        let mut rem = dt_total;
        let mut iters = 0;
        while rem >= MIN_TICK_TIME && iters < max_iters {
            iters += 1;
            let mut dt = rem;
            if dt > max_step && iters < max_iters {
                let half = dt * 0.5;
                dt = if max_step <= half { max_step } else { half };
            }
            if dt < MIN_TICK_TIME {
                dt = MIN_TICK_TIME;
            }
            rem -= dt;
            let old_vz = vz;
            let mut new_vz = vz + gravity_z * dt;
            if -new_vz > terminal_vel {
                new_vz = -terminal_vel;
            }
            z += 0.5 * (old_vz + new_vz) * dt;
            vz = new_vz;
        }
        (z, vz)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn swim_step_z(
        mut vz: f32,
        accel_z: f32,
        dt: f32,
        fluid_friction: f32,
        depth: f32,
        buoyancy: f32,
        gravity_z: f32,
        max_swim_speed: f32,
    ) -> f32 {
        let f = fluid_friction * 0.5 * depth;
        // CalcVelocity fluid path (accel_z > 0, 1D along Z):
        let mut v = Vec3::new(0.0, 0.0, vz);
        if accel_z != 0.0 {
            let dir = Vec3::new(0.0, 0.0, accel_z.signum());
            let speed = v.size();
            v -= (v - dir * speed) * (dt * f).min(1.0);
        }
        v = v * (1.0 - (dt * f).min(1.0));
        v.z += accel_z * dt;
        v = v.clamped_to_max_size(max_swim_speed);
        vz = v.z + gravity_z * dt * (1.0 - buoyancy * depth);
        vz
    }
}

#[test]
fn trace_compare_walking_30hz_and_120hz_and_10hz_substep() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let cfg = MovementConfig::default();

    for &hz in &[10.0_f32, 30.0_f32, 60.0_f32, 120.0_f32] {
        let dt = 1.0 / hz;
        let ticks = (2.0 * hz) as usize;
        let mut cm = CharacterMovement::new(
            Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
            capsule,
            cfg,
        );
        // Spawning into walking finds the floor (OnMovementModeChanged) before the first tick.
        cm.set_movement_mode(MovementMode::Falling, 0, &world);
        cm.set_movement_mode(MovementMode::Walking, 0, &world);

        // Reference state advancing with exact stock UE 4.5 substepping.
        let mut ref_x = 0.0_f32;
        let mut ref_vx = 0.0_f32;

        for t in 0..ticks {
            // Accelerate for first 1.0 s, brake for second 1.0 s.
            let accel_x = if (t as f32) * dt < 1.0 { 2048.0 } else { 0.0 };
            cm.prepare_input_acceleration(Vec3::new(accel_x, 0.0, 0.0));
            cm.perform_movement(dt, &world);

            let mut rem = dt;
            let mut iter = 0;
            while rem >= MIN_TICK_TIME && iter < cfg.max_simulation_iterations {
                iter += 1;
                let step = get_simulation_time_step(
                    rem,
                    iter,
                    cfg.max_simulation_time_step,
                    cfg.max_simulation_iterations,
                );
                rem -= step;
                if accel_x == 0.0 {
                    ref_vx = stock_ue45_ref::braking_1d(
                        ref_vx,
                        step,
                        cfg.ground_friction,
                        cfg.braking_deceleration_walking,
                    );
                } else {
                    ref_vx = (ref_vx + accel_x * step).min(cfg.max_walk_speed);
                }
                let dx = ref_vx * step;
                if dx.abs() < SMALL_NUMBER {
                    rem = 0.0;
                } else {
                    let old_x = ref_x;
                    ref_x += dx;
                    ref_vx = (ref_x - old_x) / step;
                }
            }

            assert_eq!(
                cm.velocity.x.to_bits(),
                ref_vx.to_bits(),
                "hz={hz} tick={t}: vel bit mismatch got={} ref={}",
                cm.velocity.x,
                ref_vx
            );
            assert_eq!(
                cm.location.x.to_bits(),
                ref_x.to_bits(),
                "hz={hz} tick={t}: pos bit mismatch got={} ref={}",
                cm.location.x,
                ref_x
            );
            assert_eq!(cm.movement_mode, MovementMode::Walking);
        }
    }
}

#[test]
fn trace_compare_falling_bit_exact_30hz_120hz_and_10hz() {
    let world = AnalyticalWorld::flat_floor(-100_000.0);
    let capsule = CapsuleShape::default();
    let cfg = MovementConfig::default();

    for &hz in &[10.0_f32, 30.0_f32, 120.0_f32] {
        let dt = 1.0 / hz;
        let ticks = (3.0 * hz) as usize;
        let mut cm = CharacterMovement::new(Vec3::new(0.0, 0.0, 50_000.0), capsule, cfg);
        cm.set_movement_mode(MovementMode::Falling, 0, &world);
        cm.velocity.z = 420.0;

        let mut ref_z = 50_000.0_f32;
        let mut ref_vz = 420.0_f32;

        for t in 0..ticks {
            cm.perform_movement(dt, &world);
            let (nz, nvz) = stock_ue45_ref::fall_step_z(
                ref_z,
                ref_vz,
                dt,
                cfg.gravity_z(),
                cfg.terminal_velocity,
                cfg.max_simulation_time_step,
                cfg.max_simulation_iterations,
            );
            ref_z = nz;
            ref_vz = nvz;

            // Bit-identical f32 comparison!
            assert_eq!(
                cm.velocity.z.to_bits(),
                ref_vz.to_bits(),
                "hz={hz} tick={t}: vz bit mismatch got={} ref={}",
                cm.velocity.z,
                ref_vz
            );
            assert_eq!(
                cm.location.z.to_bits(),
                ref_z.to_bits(),
                "hz={hz} tick={t}: z bit mismatch got={} ref={}",
                cm.location.z,
                ref_z
            );
        }
    }
}

#[test]
fn trace_compare_braking_and_swimming_bit_exact() {
    let cfg = MovementConfig::default();

    // Braking bit-exact across multiple dt values (including > 1/33 substepping).
    for &dt in &[1.0 / 120.0, 1.0 / 60.0, 1.0 / 30.0, 0.05, 0.1] {
        let mut v = Vec3::new(580.0, 0.0, 0.0);
        apply_velocity_braking(&mut v, dt, cfg.ground_friction, cfg.braking_deceleration_walking);
        let ref_vx = stock_ue45_ref::braking_1d(
            580.0,
            dt,
            cfg.ground_friction,
            cfg.braking_deceleration_walking,
        );
        assert_eq!(v.x.to_bits(), ref_vx.to_bits(), "dt={dt}: got={} ref={}", v.x, ref_vx);
    }

    // Swimming buoyancy + fluid drag trace check (underwater at depth = 1.0).
    let mut water_world = AnalyticalWorld::flat_floor(-10_000.0);
    water_world.add_water(
        Vec3::new(-1000.0, -1000.0, -10_000.0),
        Vec3::new(1000.0, 1000.0, 0.0),
        0.3,
    );
    let mut swim_cfg = MovementConfig::default();
    swim_cfg.buoyancy = 0.8; // slight sink
    let capsule = CapsuleShape::default();
    let mut cm = CharacterMovement::new(Vec3::new(0.0, 0.0, -500.0), capsule, swim_cfg);
    cm.set_movement_mode(MovementMode::Swimming, 0, &water_world);

    let dt = 1.0 / 30.0;
    let mut ref_vz = 0.0_f32;
    let mut ref_z = -500.0_f32;
    for t in 0..30 {
        // Full-stick vertical acceleration (2048.0 -> analog_input_modifier = 1.0).
        cm.prepare_input_acceleration(Vec3::new(0.0, 0.0, 2048.0));
        cm.perform_movement(dt, &water_world);
        let new_vz = stock_ue45_ref::swim_step_z(
            ref_vz,
            2048.0,
            dt,
            0.3,
            1.0,
            swim_cfg.buoyancy,
            swim_cfg.gravity_z(),
            swim_cfg.max_swim_speed,
        );
        let old_z = ref_z;
        ref_z += new_vz * dt;
        ref_vz = (ref_z - old_z) / dt;
        assert_eq!(
            cm.velocity.z.to_bits(),
            ref_vz.to_bits(),
            "swim tick={t}: got={} ref={}",
            cm.velocity.z,
            ref_vz
        );
    }
}

/// Deterministic xorshift64* PRNG (zero external crate deps) for reproducible fuzz/property tests.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32)
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

#[test]
fn property_fuzz_determinism_finiteness_and_lockstep_zero_drift() {
    let mut world = AnalyticalWorld::flat_floor(0.0);
    // Add steps, walls, platforms, and a water basin.
    world.add_aabb(Vec3::new(200.0, -300.0, 0.0), Vec3::new(500.0, 300.0, 35.0));
    world.add_aabb(Vec3::new(600.0, -300.0, 0.0), Vec3::new(700.0, 300.0, 200.0));
    world.add_water(Vec3::new(-800.0, -400.0, -500.0), Vec3::new(-200.0, 400.0, 250.0), 0.3);

    let capsule = CapsuleShape::default();
    let start = Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST);
    let net_cfg = NetworkConfig::default();

    let mut run_a = CharacterMovement::new(start, capsule, MovementConfig::default());
    let mut run_b = CharacterMovement::new(start, capsule, MovementConfig::default());
    let mut server_data = ServerPredictionData::default();
    let mut rng = Rng(0xDEAD_BEEF_CAFE_BABE);

    let mut ts = 0.0_f32;
    let mut accepted_count = 0usize;

    for tick in 0..1000 {
        let dt = match tick % 4 {
            0 => 1.0 / 30.0,
            1 => 1.0 / 60.0,
            2 => 1.0 / 120.0,
            _ => 0.04,
        };
        let prev_ts = ts;
        ts += dt;
        // Exact UE4 client saved-move dt = TimeStamp - PrevTimeStamp so client & server share f32 dt.
        let effective_dt = ts - prev_ts;

        let raw_accel = Vec3::new(
            rng.range(-2500.0, 2500.0),
            rng.range(-2500.0, 2500.0),
            rng.range(-1000.0, 1000.0),
        );
        let mut flag_bits = 0u8;
        if rng.next_f32() < 0.05 {
            flag_bits |= CompressedFlags::JUMP_PRESSED;
        }
        if rng.next_f32() < 0.1 {
            flag_bits |= CompressedFlags::WANTS_TO_CROUCH;
        }
        if rng.next_f32() < 0.05 {
            flag_bits |= CompressedFlags::WANTS_TO_PRONE;
        }
        let flags = CompressedFlags(flag_bits);
        let rot = Rotator::from_packed_view(
            Rotator::new(rng.range(-45.0, 45.0), rng.range(0.0, 360.0), 0.0).to_packed_view(),
        );
        let input = MovementInput {
            acceleration: raw_accel.net_quantize_100(),
            control_rotation: rot,
            compressed_flags: flags,
        };

        // Run A directly via MoveAutonomous; Run B via ServerMove (quantized wire path).
        run_a.move_autonomous(ts, effective_dt, input, &world);
        let outcome = run_b.server_move(
            ServerMoveInput {
                timestamp: ts,
                // InAccel is an FVector_NetQuantize100 RPC parameter: the wire delivers it
                // quantized and ServerMove_Implementation (0x1424d9670) uses it as received.
                in_accel: raw_accel.net_quantize_100(),
                client_loc: run_a.location,
                compressed_flags: flags,
                client_roll: 0,
                view: rot.to_packed_view(),
                client_movement_base: None,
                client_base_bone_name: ark_movement::BoneName::NONE,
                client_movement_mode: run_a.movement_mode.pack_network(run_a.custom_movement_mode),
            },
            &ark_movement::ServerMoveContext::player(ts as f64, ts as f64),
            &mut server_data,
            &net_cfg,
            &world,
        );

        // Invariant 1: all state remains finite.
        assert!(run_a.location.is_finite(), "NaN/Inf location at tick {tick}");
        assert!(run_a.velocity.is_finite(), "NaN/Inf velocity at tick {tick}");
        assert!(run_b.location.is_finite(), "NaN/Inf server location at tick {tick}");
        assert!(run_b.velocity.is_finite(), "NaN/Inf server velocity at tick {tick}");

        // Invariant 2: never falls beneath the infinite floor plane Z=0.
        assert!(
            run_a.location.z >= run_a.capsule.half_height - 1.0,
            "fell through floor at tick {tick}: z={}",
            run_a.location.z
        );

        // Invariant 3: client and server stay bit-identical (0 ULP) and produce zero corrections.
        assert_eq!(run_a.movement_mode, run_b.movement_mode, "mode drift at tick {tick}");
        assert_eq!(run_a.location.x.to_bits(), run_b.location.x.to_bits(), "x drift at tick {tick}");
        assert_eq!(run_a.location.y.to_bits(), run_b.location.y.to_bits(), "y drift at tick {tick}");
        assert_eq!(run_a.location.z.to_bits(), run_b.location.z.to_bits(), "z drift at tick {tick}");
        assert_eq!(run_a.velocity.x.to_bits(), run_b.velocity.x.to_bits(), "vx drift at tick {tick}");
        assert_eq!(run_a.velocity.y.to_bits(), run_b.velocity.y.to_bits(), "vy drift at tick {tick}");
        assert_eq!(run_a.velocity.z.to_bits(), run_b.velocity.z.to_bits(), "vz drift at tick {tick}");
        assert!(
            matches!(outcome, ReconcileOutcome::Accepted { .. }),
            "unexpected correction at tick {tick}: {outcome:?}"
        );
        accepted_count += 1;
    }
    assert_eq!(accepted_count, 1000);
}

#[test]
fn property_calc_velocity_and_fall_velocity_invariants() {
    let cfg = MovementConfig::default();
    let mut rng = Rng(0x1234_5678_9ABC_DEF0);

    for _ in 0..500 {
        let mut vel = Vec3::new(rng.range(-500.0, 500.0), rng.range(-500.0, 500.0), 0.0);
        let mut accel = Vec3::new(rng.range(-2048.0, 2048.0), rng.range(-2048.0, 2048.0), 0.0);
        let mut analog = rng.range(0.1, 1.0);
        let dt = rng.range(0.001, 0.05);
        let max_spd = cfg.max_walk_speed;

        let init_speed = vel.size();
        calc_velocity(
            &mut vel,
            &mut accel,
            &mut analog,
            &cfg,
            CalcVelocityInput {
                delta_time: dt,
                friction: cfg.ground_friction,
                fluid: false,
                braking_deceleration: cfg.braking_deceleration_walking,
                max_speed: max_spd,
                max_accel: cfg.max_acceleration,
                forward_dir: Vec3::FORWARD,
                is_walking_or_falling: true,
                has_requested_velocity: false,
                requested_velocity: Vec3::ZERO,
                requested_move_with_max_speed: false,
            },
        );
        assert!(vel.is_finite());
        // Never exceeds max(init_speed, max_spd) by more than float epsilon.
        assert!(vel.size() <= init_speed.max(max_spd) + 1e-2);

        // NewFallVelocity never exceeds terminal velocity along gravity.
        let fall_v = new_fall_velocity(
            Vec3::new(rng.range(-200.0, 200.0), rng.range(-200.0, 200.0), rng.range(-5000.0, 500.0)),
            Vec3::new(0.0, 0.0, cfg.gravity_z()),
            dt,
            MovementMode::Falling,
            &cfg,
            0.0,
            0.0,
        );
        assert!(fall_v.is_finite());
        assert!(fall_v.z >= -cfg.terminal_velocity - 1e-2);
    }
}
