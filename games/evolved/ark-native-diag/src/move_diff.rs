//! Offline movement and physics trace diff oracle (`move-diff`): compact binary (`ARKM`) and JSONL
//! tick-trace codec plus a sub-10 ms comparator with per-field tolerances that reports the exact
//! first divergent tick, actor, field, delta, preceding input, and aggregate RMSE/max-drift stats.

use crate::json::{JsonObj, JsonValue, parse as parse_json};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;
use ue_archive::{Reader, Writer};

/// Binary magic for compact `.arkmove` movement traces.
pub const MOVE_TRACE_MAGIC: [u8; 4] = *b"ARKM";
pub const MOVE_TRACE_VERSION: u16 = 1;

/// 3D vector in UE4 world units (cm or cm/s or unit normal).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dist_sq(self, other: Self) -> f64 {
        let dx = f64::from(self.x) - f64::from(other.x);
        let dy = f64::from(self.y) - f64::from(other.y);
        let dz = f64::from(self.z) - f64::from(other.z);
        dx * dx + dy * dy + dz * dz
    }

    pub fn dist(self, other: Self) -> f64 {
        self.dist_sq(other).sqrt()
    }

    pub fn fmt_compact(self) -> String {
        format!("({:.3}, {:.3}, {:.3})", self.x, self.y, self.z)
    }
}

/// UE4 `FRotator` in degrees `(pitch, yaw, roll)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    /// Shortest-arc angular difference in degrees across `(pitch, yaw, roll)` using Euclidean norm.
    pub fn angular_delta(self, other: Self) -> f64 {
        let dp = angle_delta_deg(self.pitch, other.pitch);
        let dy = angle_delta_deg(self.yaw, other.yaw);
        let dr = angle_delta_deg(self.roll, other.roll);
        (dp * dp + dy * dy + dr * dr).sqrt()
    }

    pub fn fmt_compact(self) -> String {
        format!("(P={:.3}, Y={:.3}, R={:.3})", self.pitch, self.yaw, self.roll)
    }
}

/// Shortest signed angular difference in `[-180, 180]` degrees.
pub fn angle_delta_deg(a: f32, b: f32) -> f64 {
    let mut d = (f64::from(b) - f64::from(a)) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d < -180.0 {
        d += 360.0;
    }
    d
}

/// Standard player/pawn movement input bits.
pub mod input_bits {
    pub const FWD: u32 = 1 << 0;
    pub const BACK: u32 = 1 << 1;
    pub const LEFT: u32 = 1 << 2;
    pub const RIGHT: u32 = 1 << 3;
    pub const JUMP: u32 = 1 << 4;
    pub const CROUCH: u32 = 1 << 5;
    pub const SPRINT: u32 = 1 << 6;
    pub const SWIM_UP: u32 = 1 << 7;
    pub const SWIM_DOWN: u32 = 1 << 8;
    pub const ATTACK: u32 = 1 << 9;
    pub const ALT_ATTACK: u32 = 1 << 10;
    pub const INTERACT: u32 = 1 << 11;

    pub fn format_bits(bits: u32) -> String {
        const TABLE: &[(u32, &str)] = &[
            (FWD, "FWD"),
            (BACK, "BACK"),
            (LEFT, "LEFT"),
            (RIGHT, "RIGHT"),
            (JUMP, "JUMP"),
            (CROUCH, "CROUCH"),
            (SPRINT, "SPRINT"),
            (SWIM_UP, "SWIM_UP"),
            (SWIM_DOWN, "SWIM_DOWN"),
            (ATTACK, "ATTACK"),
            (ALT_ATTACK, "ALT_ATTACK"),
            (INTERACT, "INTERACT"),
        ];
        let mut names = Vec::new();
        let mut known_mask = 0u32;
        for &(bit, name) in TABLE {
            known_mask |= bit;
            if bits & bit != 0 {
                names.push(name.to_string());
            }
        }
        let extra = bits & !known_mask;
        if extra != 0 {
            names.push(format!("0x{extra:x}"));
        }
        if names.is_empty() {
            "IDLE (0x0000)".to_string()
        } else {
            format!("{} (0x{bits:04x})", names.join("|"))
        }
    }
}

/// Formats UE 4.5 `EMovementMode` byte.
pub fn movement_mode_name(mode: u8) -> String {
    match mode {
        0 => "None(0)".into(),
        1 => "Walking(1)".into(),
        2 => "NavWalking(2)".into(),
        3 => "Falling(3)".into(),
        4 => "Swimming(4)".into(),
        5 => "Flying(5)".into(),
        n => format!("Custom({n})"),
    }
}

/// One actor's movement and physics state on a single simulation tick.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveSample {
    pub tick: u64,
    pub dt: f32,
    pub actor_id: u32,
    pub actor_name: String,
    pub input_bits: u32,
    pub position: Vec3,
    pub velocity: Vec3,
    pub rotation: Rotator,
    pub movement_mode: u8,
    pub base_actor: u32,
    pub ground_normal: Vec3,
    pub floor_distance: f32,
}

/// Ordered sequence of movement/physics tick samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoveTrace {
    pub samples: Vec<MoveSample>,
}

/// Per-field tolerances for movement/physics trace comparison.
#[derive(Clone, Copy, Debug)]
pub struct MoveTolerances {
    pub dt_tol: f64,
    pub pos_tol: f64,
    pub vel_tol: f64,
    pub rot_tol: f64,
    pub normal_tol: f64,
    pub floor_dist_tol: f64,
    pub require_same_input: bool,
    pub require_same_mode: bool,
    pub require_same_base: bool,
    pub max_diffs: usize,
}

impl Default for MoveTolerances {
    fn default() -> Self {
        Self {
            dt_tol: 1e-5,
            pos_tol: 0.1,        // 1 mm in UE4 cm
            vel_tol: 0.5,        // 0.5 cm/s
            rot_tol: 0.05,       // 0.05 deg
            normal_tol: 1e-3,    // unit vector norm
            floor_dist_tol: 0.1, // 1 mm
            require_same_input: true,
            require_same_mode: true,
            require_same_base: true,
            max_diffs: 5,
        }
    }
}

/// Field where a movement sample diverged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveField {
    SampleCount,
    Tick,
    ActorId,
    Dt,
    InputBits,
    MovementMode,
    BaseActor,
    Position,
    Velocity,
    Rotation,
    GroundNormal,
    FloorDistance,
}

impl MoveField {
    pub fn as_str(self) -> &'static str {
        match self {
            MoveField::SampleCount => "sample_count",
            MoveField::Tick => "tick",
            MoveField::ActorId => "actor_id",
            MoveField::Dt => "dt",
            MoveField::InputBits => "input_bits",
            MoveField::MovementMode => "movement_mode",
            MoveField::BaseActor => "base_actor",
            MoveField::Position => "position",
            MoveField::Velocity => "velocity",
            MoveField::Rotation => "rotation",
            MoveField::GroundNormal => "ground_normal",
            MoveField::FloorDistance => "floor_distance",
        }
    }
}

/// Recorded input on a tick (used to show the preceding input that drove a divergence).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSnapshot {
    pub tick: u64,
    pub bits: u32,
}

/// One diagnosed movement/physics divergence.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveDivergence {
    pub sample_index: usize,
    pub tick: u64,
    pub actor_id: u32,
    pub actor_name: String,
    pub field: MoveField,
    pub expected: String,
    pub actual: String,
    pub delta: f64,
    pub tolerance: f64,
    pub current_input: InputSnapshot,
    pub preceding_input: Option<InputSnapshot>,
}

/// Aggregate RMSE and max-drift statistics across all matched samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoveStats {
    pub ticks_compared: usize,
    pub samples_compared: usize,
    pub divergent_samples: usize,
    pub mode_mismatches: usize,
    pub base_mismatches: usize,
    pub input_mismatches: usize,
    pub pos_rmse: f64,
    pub pos_max_drift: f64,
    pub pos_max_drift_tick: u64,
    pub pos_max_drift_actor: u32,
    pub vel_rmse: f64,
    pub vel_max_drift: f64,
    pub vel_max_drift_tick: u64,
    pub rot_rmse: f64,
    pub rot_max_drift: f64,
    pub rot_max_drift_tick: u64,
    pub normal_rmse: f64,
    pub normal_max_drift: f64,
    pub floor_dist_rmse: f64,
    pub floor_dist_max_drift: f64,
}

/// Complete movement diff oracle report.
#[derive(Clone, Debug)]
pub struct MoveDiffReport {
    pub expected_samples: usize,
    pub actual_samples: usize,
    pub elapsed_ms: f64,
    pub stats: MoveStats,
    pub divergences: Vec<MoveDivergence>,
}

impl MoveDiffReport {
    pub fn is_within_tolerance(&self) -> bool {
        self.divergences.is_empty()
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let status = if self.is_within_tolerance() { "PASS" } else { "FAIL" };
        let s = &self.stats;
        let _ = writeln!(
            out,
            "move-diff [{status}]: {} ticks ({} samples, {} divergent) in {:.3} ms — {} recorded divergence(s)",
            s.ticks_compared,
            s.samples_compared,
            s.divergent_samples,
            self.elapsed_ms,
            self.divergences.len(),
        );
        let _ = writeln!(
            out,
            "  aggregate: pos_rmse={:.4} cm (max {:.4} cm @ tick {} actor {}) | vel_rmse={:.4} cm/s (max {:.4} @ tick {}) | rot_rmse={:.4} deg (max {:.4} @ tick {})",
            s.pos_rmse,
            s.pos_max_drift,
            s.pos_max_drift_tick,
            s.pos_max_drift_actor,
            s.vel_rmse,
            s.vel_max_drift,
            s.vel_max_drift_tick,
            s.rot_rmse,
            s.rot_max_drift,
            s.rot_max_drift_tick,
        );
        let _ = writeln!(
            out,
            "  ground:    normal_rmse={:.5} (max {:.5}) | floor_dist_rmse={:.4} cm (max {:.4} cm) | mismatches: mode={} base={} input={}",
            s.normal_rmse,
            s.normal_max_drift,
            s.floor_dist_rmse,
            s.floor_dist_max_drift,
            s.mode_mismatches,
            s.base_mismatches,
            s.input_mismatches,
        );
        for d in &self.divergences {
            let prev = match d.preceding_input {
                Some(p) => format!("tick {} {}", p.tick, input_bits::format_bits(p.bits)),
                None => "<none>".to_string(),
            };
            let _ = writeln!(
                out,
                "  divergence [sample #{} tick={} actor={} ({}) field={}]: expected {} vs actual {} (delta={:.5} > tol={:.5})",
                d.sample_index,
                d.tick,
                d.actor_id,
                d.actor_name,
                d.field.as_str(),
                d.expected,
                d.actual,
                d.delta,
                d.tolerance,
            );
            let _ = writeln!(
                out,
                "    input: current={} | preceding={prev}",
                input_bits::format_bits(d.current_input.bits),
            );
        }
        out
    }

    pub fn to_json(&self) -> String {
        let s = &self.stats;
        let mut stats_obj = JsonObj::new();
        stats_obj
            .u64("ticks_compared", s.ticks_compared as u64)
            .u64("samples_compared", s.samples_compared as u64)
            .u64("divergent_samples", s.divergent_samples as u64)
            .u64("mode_mismatches", s.mode_mismatches as u64)
            .u64("base_mismatches", s.base_mismatches as u64)
            .u64("input_mismatches", s.input_mismatches as u64)
            .f64("pos_rmse", s.pos_rmse)
            .f64("pos_max_drift", s.pos_max_drift)
            .u64("pos_max_drift_tick", s.pos_max_drift_tick)
            .u64("pos_max_drift_actor", s.pos_max_drift_actor as u64)
            .f64("vel_rmse", s.vel_rmse)
            .f64("vel_max_drift", s.vel_max_drift)
            .u64("vel_max_drift_tick", s.vel_max_drift_tick)
            .f64("rot_rmse", s.rot_rmse)
            .f64("rot_max_drift", s.rot_max_drift)
            .u64("rot_max_drift_tick", s.rot_max_drift_tick)
            .f64("normal_rmse", s.normal_rmse)
            .f64("normal_max_drift", s.normal_max_drift)
            .f64("floor_dist_rmse", s.floor_dist_rmse)
            .f64("floor_dist_max_drift", s.floor_dist_max_drift);

        let mut divs = String::from("[");
        for (i, d) in self.divergences.iter().enumerate() {
            if i > 0 {
                divs.push(',');
            }
            let mut obj = JsonObj::new();
            obj.u64("sample_index", d.sample_index as u64)
                .u64("tick", d.tick)
                .u64("actor_id", d.actor_id as u64)
                .str("actor_name", &d.actor_name)
                .str("field", d.field.as_str())
                .str("expected", &d.expected)
                .str("actual", &d.actual)
                .f64("delta", d.delta)
                .f64("tolerance", d.tolerance)
                .u64("current_input_bits", d.current_input.bits as u64)
                .str("current_input", &input_bits::format_bits(d.current_input.bits));
            if let Some(prev) = d.preceding_input {
                obj.u64("preceding_input_tick", prev.tick)
                    .u64("preceding_input_bits", prev.bits as u64)
                    .str("preceding_input", &input_bits::format_bits(prev.bits));
            }
            divs.push_str(&obj.finish());
        }
        divs.push(']');

        let mut root = JsonObj::new();
        root.str("schema", "ark-move-diff/v1")
            .bool("pass", self.is_within_tolerance())
            .u64("expected_samples", self.expected_samples as u64)
            .u64("actual_samples", self.actual_samples as u64)
            .f64("elapsed_ms", (self.elapsed_ms * 1000.0).round() / 1000.0)
            .raw("stats", &stats_obj.finish())
            .raw("divergences", &divs);
        root.finish()
    }
}

/// Compares two movement/physics traces in a single linear pass, computing exact first divergence(s)
/// with preceding input context and full aggregate RMSE/max-drift statistics.
pub fn diff_moves(expected: &MoveTrace, actual: &MoveTrace, tol: &MoveTolerances) -> MoveDiffReport {
    let started = Instant::now();
    let shared = expected.samples.len().min(actual.samples.len());
    let limit = tol.max_diffs.max(1);

    let mut divergences: Vec<MoveDivergence> = Vec::new();
    let mut prev_input_by_actor: HashMap<u32, InputSnapshot> = HashMap::new();
    let mut distinct_ticks: BTreeSet<u64> = BTreeSet::new();

    let mut pos_sq_sum = 0.0f64;
    let mut vel_sq_sum = 0.0f64;
    let mut rot_sq_sum = 0.0f64;
    let mut norm_sq_sum = 0.0f64;
    let mut floor_sq_sum = 0.0f64;

    let mut stats = MoveStats::default();

    for idx in 0..shared {
        let e = &expected.samples[idx];
        let a = &actual.samples[idx];
        distinct_ticks.insert(e.tick);
        stats.samples_compared += 1;

        let prev_in = prev_input_by_actor.get(&e.actor_id).copied();
        let cur_in = InputSnapshot { tick: e.tick, bits: e.input_bits };

        let pos_sq = e.position.dist_sq(a.position);
        let pos_d = pos_sq.sqrt();
        pos_sq_sum += pos_sq;
        if pos_d > stats.pos_max_drift {
            stats.pos_max_drift = pos_d;
            stats.pos_max_drift_tick = e.tick;
            stats.pos_max_drift_actor = e.actor_id;
        }

        let vel_sq = e.velocity.dist_sq(a.velocity);
        let vel_d = vel_sq.sqrt();
        vel_sq_sum += vel_sq;
        if vel_d > stats.vel_max_drift {
            stats.vel_max_drift = vel_d;
            stats.vel_max_drift_tick = e.tick;
        }

        let rot_d = e.rotation.angular_delta(a.rotation);
        rot_sq_sum += rot_d * rot_d;
        if rot_d > stats.rot_max_drift {
            stats.rot_max_drift = rot_d;
            stats.rot_max_drift_tick = e.tick;
        }

        let norm_sq = e.ground_normal.dist_sq(a.ground_normal);
        let norm_d = norm_sq.sqrt();
        norm_sq_sum += norm_sq;
        if norm_d > stats.normal_max_drift {
            stats.normal_max_drift = norm_d;
        }

        let floor_d = (f64::from(e.floor_distance) - f64::from(a.floor_distance)).abs();
        floor_sq_sum += floor_d * floor_d;
        if floor_d > stats.floor_dist_max_drift {
            stats.floor_dist_max_drift = floor_d;
        }

        if e.movement_mode != a.movement_mode {
            stats.mode_mismatches += 1;
        }
        if e.base_actor != a.base_actor {
            stats.base_mismatches += 1;
        }
        if e.input_bits != a.input_bits {
            stats.input_mismatches += 1;
        }

        let first_field = first_divergent_field(e, a, tol, pos_d, vel_d, rot_d, norm_d, floor_d);
        if let Some((field, exp_s, act_s, delta, field_tol)) = first_field {
            stats.divergent_samples += 1;
            if divergences.len() < limit {
                divergences.push(MoveDivergence {
                    sample_index: idx,
                    tick: e.tick,
                    actor_id: e.actor_id,
                    actor_name: e.actor_name.clone(),
                    field,
                    expected: exp_s,
                    actual: act_s,
                    delta,
                    tolerance: field_tol,
                    current_input: cur_in,
                    preceding_input: prev_in,
                });
            }
        }

        prev_input_by_actor.insert(e.actor_id, cur_in);
    }

    if expected.samples.len() != actual.samples.len() && divergences.len() < limit {
        let sample = expected.samples.get(shared).or_else(|| actual.samples.get(shared));
        let (tick, actor_id, actor_name, bits) = match sample {
            Some(s) => (s.tick, s.actor_id, s.actor_name.clone(), s.input_bits),
            None => (0, 0, String::new(), 0),
        };
        divergences.push(MoveDivergence {
            sample_index: shared,
            tick,
            actor_id,
            actor_name,
            field: MoveField::SampleCount,
            expected: expected.samples.len().to_string(),
            actual: actual.samples.len().to_string(),
            delta: (expected.samples.len() as f64 - actual.samples.len() as f64).abs(),
            tolerance: 0.0,
            current_input: InputSnapshot { tick, bits },
            preceding_input: prev_input_by_actor.get(&actor_id).copied(),
        });
    }

    let n = stats.samples_compared.max(1) as f64;
    stats.ticks_compared = distinct_ticks.len();
    stats.pos_rmse = (pos_sq_sum / n).sqrt();
    stats.vel_rmse = (vel_sq_sum / n).sqrt();
    stats.rot_rmse = (rot_sq_sum / n).sqrt();
    stats.normal_rmse = (norm_sq_sum / n).sqrt();
    stats.floor_dist_rmse = (floor_sq_sum / n).sqrt();

    MoveDiffReport {
        expected_samples: expected.samples.len(),
        actual_samples: actual.samples.len(),
        elapsed_ms: started.elapsed().as_secs_f64() * 1_000.0,
        stats,
        divergences,
    }
}

#[allow(clippy::too_many_arguments)]
fn first_divergent_field(
    e: &MoveSample,
    a: &MoveSample,
    tol: &MoveTolerances,
    pos_d: f64,
    vel_d: f64,
    rot_d: f64,
    norm_d: f64,
    floor_d: f64,
) -> Option<(MoveField, String, String, f64, f64)> {
    if e.tick != a.tick {
        return Some((
            MoveField::Tick,
            e.tick.to_string(),
            a.tick.to_string(),
            (e.tick as f64 - a.tick as f64).abs(),
            0.0,
        ));
    }
    if e.actor_id != a.actor_id {
        return Some((
            MoveField::ActorId,
            format!("{} ({})", e.actor_id, e.actor_name),
            format!("{} ({})", a.actor_id, a.actor_name),
            (e.actor_id as f64 - a.actor_id as f64).abs(),
            0.0,
        ));
    }
    let dt_d = (f64::from(e.dt) - f64::from(a.dt)).abs();
    if dt_d > tol.dt_tol {
        return Some((
            MoveField::Dt,
            format!("{:.6}", e.dt),
            format!("{:.6}", a.dt),
            dt_d,
            tol.dt_tol,
        ));
    }
    if tol.require_same_input && e.input_bits != a.input_bits {
        return Some((
            MoveField::InputBits,
            input_bits::format_bits(e.input_bits),
            input_bits::format_bits(a.input_bits),
            (e.input_bits ^ a.input_bits).count_ones() as f64,
            0.0,
        ));
    }
    if tol.require_same_mode && e.movement_mode != a.movement_mode {
        return Some((
            MoveField::MovementMode,
            movement_mode_name(e.movement_mode),
            movement_mode_name(a.movement_mode),
            (i32::from(e.movement_mode) - i32::from(a.movement_mode)).abs() as f64,
            0.0,
        ));
    }
    if tol.require_same_base && e.base_actor != a.base_actor {
        return Some((
            MoveField::BaseActor,
            e.base_actor.to_string(),
            a.base_actor.to_string(),
            1.0,
            0.0,
        ));
    }
    if pos_d > tol.pos_tol || !pos_d.is_finite() {
        return Some((
            MoveField::Position,
            e.position.fmt_compact(),
            a.position.fmt_compact(),
            pos_d,
            tol.pos_tol,
        ));
    }
    if vel_d > tol.vel_tol || !vel_d.is_finite() {
        return Some((
            MoveField::Velocity,
            e.velocity.fmt_compact(),
            a.velocity.fmt_compact(),
            vel_d,
            tol.vel_tol,
        ));
    }
    if rot_d > tol.rot_tol || !rot_d.is_finite() {
        return Some((
            MoveField::Rotation,
            e.rotation.fmt_compact(),
            a.rotation.fmt_compact(),
            rot_d,
            tol.rot_tol,
        ));
    }
    if norm_d > tol.normal_tol || !norm_d.is_finite() {
        return Some((
            MoveField::GroundNormal,
            e.ground_normal.fmt_compact(),
            a.ground_normal.fmt_compact(),
            norm_d,
            tol.normal_tol,
        ));
    }
    if floor_d > tol.floor_dist_tol || !floor_d.is_finite() {
        return Some((
            MoveField::FloorDistance,
            format!("{:.4}", e.floor_distance),
            format!("{:.4}", a.floor_distance),
            floor_d,
            tol.floor_dist_tol,
        ));
    }
    None
}

/// Encodes a [`MoveTrace`] into the compact binary `ARKM` format.
pub fn encode_binary(trace: &MoveTrace) -> Vec<u8> {
    let mut names: Vec<&str> = Vec::new();
    let mut intern: HashMap<&str, u32> = HashMap::new();
    let mut name_ids = Vec::with_capacity(trace.samples.len());
    for s in &trace.samples {
        let id = if let Some(&id) = intern.get(s.actor_name.as_str()) {
            id
        } else {
            let id = names.len() as u32;
            names.push(&s.actor_name);
            intern.insert(&s.actor_name, id);
            id
        };
        name_ids.push(id);
    }

    let mut w = Writer::default();
    w.bytes(&MOVE_TRACE_MAGIC);
    w.u16(MOVE_TRACE_VERSION);
    w.u16(0);
    w.u32(names.len() as u32);
    for n in &names {
        w.u32(n.len() as u32);
        w.bytes(n.as_bytes());
    }
    w.u32(trace.samples.len() as u32);
    for (s, &name_id) in trace.samples.iter().zip(&name_ids) {
        w.u64(s.tick);
        w.f32(s.dt);
        w.u32(s.actor_id);
        w.u32(name_id);
        w.u32(s.input_bits);
        w.f32(s.position.x);
        w.f32(s.position.y);
        w.f32(s.position.z);
        w.f32(s.velocity.x);
        w.f32(s.velocity.y);
        w.f32(s.velocity.z);
        w.f32(s.rotation.pitch);
        w.f32(s.rotation.yaw);
        w.f32(s.rotation.roll);
        w.u8(s.movement_mode);
        w.u8(0);
        w.u16(0);
        w.u32(s.base_actor);
        w.f32(s.ground_normal.x);
        w.f32(s.ground_normal.y);
        w.f32(s.ground_normal.z);
        w.f32(s.floor_distance);
    }
    w.into_vec()
}

/// Decodes a compact binary `ARKM` trace.
pub fn decode_binary(bytes: &[u8]) -> Result<MoveTrace, String> {
    let mut r = Reader::new(bytes);
    if r.bytes(4)? != MOVE_TRACE_MAGIC {
        return Err("invalid move trace magic (expected ARKM)".into());
    }
    let version = r.u16()?;
    if version != MOVE_TRACE_VERSION {
        return Err(format!("unsupported move trace version {version}"));
    }
    let _flags = r.u16()?;
    let name_count = r.u32()? as usize;
    let mut names = Vec::with_capacity(name_count.min(4096));
    for _ in 0..name_count {
        let len = r.u32()? as usize;
        let raw = r.bytes(len)?;
        let s = std::str::from_utf8(raw).map_err(|e| format!("invalid UTF-8 actor name: {e}"))?;
        names.push(s.to_string());
    }
    let sample_count = r.u32()? as usize;
    let mut samples = Vec::with_capacity(sample_count.min(131_072));
    for _ in 0..sample_count {
        let tick = r.u64()?;
        let dt = r.f32()?;
        let actor_id = r.u32()?;
        let name_id = r.u32()? as usize;
        let actor_name = names
            .get(name_id)
            .cloned()
            .ok_or_else(|| format!("actor name id {name_id} out of bounds"))?;
        let input_bits = r.u32()?;
        let position = Vec3::new(r.f32()?, r.f32()?, r.f32()?);
        let velocity = Vec3::new(r.f32()?, r.f32()?, r.f32()?);
        let rotation = Rotator::new(r.f32()?, r.f32()?, r.f32()?);
        let movement_mode = r.u8()?;
        let _pad0 = r.u8()?;
        let _pad1 = r.u16()?;
        let base_actor = r.u32()?;
        let ground_normal = Vec3::new(r.f32()?, r.f32()?, r.f32()?);
        let floor_distance = r.f32()?;
        samples.push(MoveSample {
            tick,
            dt,
            actor_id,
            actor_name,
            input_bits,
            position,
            velocity,
            rotation,
            movement_mode,
            base_actor,
            ground_normal,
            floor_distance,
        });
    }
    Ok(MoveTrace { samples })
}

/// Encodes a [`MoveTrace`] as JSONL.
pub fn encode_jsonl(trace: &MoveTrace) -> String {
    let mut out = String::new();
    for s in &trace.samples {
        let pos = format!("[{},{},{}]", s.position.x, s.position.y, s.position.z);
        let vel = format!("[{},{},{}]", s.velocity.x, s.velocity.y, s.velocity.z);
        let rot = format!("[{},{},{}]", s.rotation.pitch, s.rotation.yaw, s.rotation.roll);
        let norm = format!("[{},{},{}]", s.ground_normal.x, s.ground_normal.y, s.ground_normal.z);
        let mut obj = JsonObj::new();
        obj.u64("tick", s.tick)
            .f32("dt", s.dt)
            .u64("actor_id", s.actor_id as u64)
            .str("actor_name", &s.actor_name)
            .u64("input_bits", s.input_bits as u64)
            .raw("pos", &pos)
            .raw("vel", &vel)
            .raw("rot", &rot)
            .u64("mode", s.movement_mode as u64)
            .u64("base_actor", s.base_actor as u64)
            .raw("ground_normal", &norm)
            .f32("floor_dist", s.floor_distance);
        out.push_str(&obj.finish());
        out.push('\n');
    }
    out
}

/// Decodes a JSONL movement trace.
pub fn decode_jsonl(text: &str) -> Result<MoveTrace, String> {
    let mut samples = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_json(trimmed).map_err(|e| format!("line {}: {e}", line_no + 1))?;
        let tick = val.get_u64("tick").ok_or_else(|| format!("line {}: missing 'tick'", line_no + 1))?;
        let dt = val.get_f64("dt").unwrap_or(1.0 / 30.0) as f32;
        let actor_id = val.get_u64("actor_id").unwrap_or(0) as u32;
        let actor_name = val.get_str("actor_name").unwrap_or("Actor").to_string();
        let input_bits = val.get_u64("input_bits").unwrap_or(0) as u32;
        let position = parse_vec3(&val, "pos", line_no + 1)?;
        let velocity = parse_vec3(&val, "vel", line_no + 1)?;
        let rot_v = parse_vec3(&val, "rot", line_no + 1)?;
        let rotation = Rotator::new(rot_v.x, rot_v.y, rot_v.z);
        let movement_mode = val.get_u64("mode").unwrap_or(1) as u8;
        let base_actor = val.get_u64("base_actor").unwrap_or(0) as u32;
        let ground_normal = parse_vec3(&val, "ground_normal", line_no + 1).unwrap_or(Vec3::new(0.0, 0.0, 1.0));
        let floor_distance = val.get_f64("floor_dist").unwrap_or(0.0) as f32;
        samples.push(MoveSample {
            tick,
            dt,
            actor_id,
            actor_name,
            input_bits,
            position,
            velocity,
            rotation,
            movement_mode,
            base_actor,
            ground_normal,
            floor_distance,
        });
    }
    Ok(MoveTrace { samples })
}

fn parse_vec3(val: &JsonValue, key: &str, line_no: usize) -> Result<Vec3, String> {
    let arr = val
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("line {line_no}: missing '{key}' [x,y,z]"))?;
    if arr.len() != 3 {
        return Err(format!("line {line_no}: '{key}' must have 3 elements"));
    }
    let x = arr[0].as_f64().ok_or_else(|| format!("line {line_no}: '{key}[0]' not a number"))? as f32;
    let y = arr[1].as_f64().ok_or_else(|| format!("line {line_no}: '{key}[1]' not a number"))? as f32;
    let z = arr[2].as_f64().ok_or_else(|| format!("line {line_no}: '{key}[2]' not a number"))? as f32;
    Ok(Vec3::new(x, y, z))
}

/// Auto-detects compact binary (`ARKM`) vs JSONL and loads a [`MoveTrace`] from disk.
pub fn load_trace(path: &Path) -> Result<MoveTrace, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.starts_with(&MOVE_TRACE_MAGIC) {
        decode_binary(&bytes)
    } else {
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("{} is not valid UTF-8 JSONL: {e}", path.display()))?;
        decode_jsonl(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(tick: u64) -> MoveSample {
        MoveSample {
            tick,
            dt: 1.0 / 30.0,
            actor_id: 7,
            actor_name: "Dino_Rex_C".into(),
            input_bits: input_bits::FWD,
            position: Vec3::new(10.0, 20.0, 30.0),
            velocity: Vec3::new(100.0, 0.0, 0.0),
            rotation: Rotator::new(0.0, 45.0, 0.0),
            movement_mode: 1,
            base_actor: 0,
            ground_normal: Vec3::new(0.0, 0.0, 1.0),
            floor_distance: 2.0,
        }
    }

    #[test]
    fn detects_mode_base_normal_and_floor_divergences() {
        let base = MoveTrace { samples: vec![sample(1), sample(2)] };

        let mut mode_diff = base.clone();
        mode_diff.samples[1].movement_mode = 3;
        let r1 = diff_moves(&base, &mode_diff, &MoveTolerances::default());
        assert_eq!(r1.divergences[0].field, MoveField::MovementMode);
        assert_eq!(r1.stats.mode_mismatches, 1);

        let mut base_diff = base.clone();
        base_diff.samples[1].base_actor = 55;
        let r2 = diff_moves(&base, &base_diff, &MoveTolerances::default());
        assert_eq!(r2.divergences[0].field, MoveField::BaseActor);
        assert_eq!(r2.stats.base_mismatches, 1);

        let mut floor_diff = base.clone();
        floor_diff.samples[1].floor_distance = 2.5;
        let r3 = diff_moves(&base, &floor_diff, &MoveTolerances::default());
        assert_eq!(r3.divergences[0].field, MoveField::FloorDistance);
    }

    #[test]
    fn angle_delta_wraps_shortest_arc() {
        assert!((angle_delta_deg(359.5, 0.5) - 1.0).abs() < 1e-6);
        assert!((angle_delta_deg(0.5, 359.5) + 1.0).abs() < 1e-6);
    }
}
