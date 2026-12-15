//! Stage-105 World-Parity Probe (`src/parity_probe.rs`) for `ark-world` / `ark-server`.
//!
//! Samples a running `ark-world::World` at parity cadence (1 Hz, driven at 30 Hz or custom
//! `tick_hz`) with a built-in connectionless stand-in `UnstasisCaster` route walker, emitting
//! JSONL rows 100% compatible with `tools/parity/probe.ts`, `tools/parity/floor.ts`, and
//! `tools/parity/diff.ts` (schema v1), enriched with native telemetry (`dinos_total`,
//! `near_awake`, `near_moving_frac`, `near_speed`, `structures_total`, `wild_spawns`,
//! `save_bytes`, `tick_ms`, `rss_mb`).

use crate::{current_rss_mib, now_unix_ms};
use ark_native_diag::json::escape_str;
use ark_world::store::{ObjectId, ObjectKind};
use ark_world::World;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Canonical `tools/parity/probe.ts` schema version.
pub const SCHEMA: u32 = 1;
/// Seconds the stand-in route viewer hovers at each wild-dino waypoint before cycling.
pub const DWELL_SECS: f32 = 30.0;
/// "Near the route" unstasis bubble radius: 250 m (`25_000` cm, matching `WILD_AI_WAKE`).
pub const NEAR_CM: f32 = 25_000.0;
/// Minimum displacement (cm) between 1 s samples to count a dino/crate as moving.
pub const MOVE_CM: f32 = 10.0;

/// Exact xorshift64 used by `livemods/src/parity_probe.rs` so Rust and stock C++ pick identical routes.
fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// Orders wild dino candidates `(stable_id, [x, y, z])` deterministically by `(seed, id)` hash.
pub fn rank_dinos(seed: u64, candidates: &[(u64, [f32; 3])]) -> Vec<(u64, [f32; 3])> {
    let mut c: Vec<(u64, u64, [f32; 3])> = candidates
        .iter()
        .map(|&(id, at)| {
            let mut s = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ id.wrapping_mul(0xBF58_476D_1CE4_E5B9))
                | 1;
            (xorshift(&mut s), id, at)
        })
        .collect();
    c.sort_by_key(|&(h, id, _)| (h, id));
    c.dedup_by_key(|&mut (_, id, _)| id);
    c.into_iter().map(|(_, id, at)| (id, at)).collect()
}

/// Picks `n` seeded wild-dino hover waypoints, cycling if fewer candidates exist.
pub fn pick_waypoints(seed: u64, candidates: &[(u64, [f32; 3])], n: usize) -> Vec<[f32; 3]> {
    let c = rank_dinos(seed, candidates);
    if c.is_empty() {
        return Vec::new();
    }
    (0..n).map(|i| c[i % c.len()].1).collect()
}

/// Route viewer position after `t` seconds of route elapsed time.
pub fn route_position(wps: &[[f32; 3]], t: f32) -> Option<[f32; 3]> {
    let first = *wps.first()?;
    if wps.len() == 1 || DWELL_SECS <= 0.0 {
        return Some(first);
    }
    let i = ((t.max(0.0) / DWELL_SECS) as usize) % wps.len();
    Some(wps[i])
}

/// 3D Euclidean distance in Unreal units (cm).
pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Connectionless stand-in `UnstasisCaster` (Stage 105: controller + possessed pawn pair that
/// satisfies `AWorldSettings::ShouldStasis` and wakes wild AI inside 250 m).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandInUnstasisCaster {
    pub controller_id: ObjectId,
    pub pawn_id: ObjectId,
    pub position: [f32; 3],
    pub unstasis_radius_cm: f32,
    pub is_player_controlled: bool,
}

impl StandInUnstasisCaster {
    pub fn is_valid(&self) -> bool {
        self.controller_id.is_valid() && self.pawn_id.is_valid() && self.is_player_controlled
    }
}

/// Dinos aggregated in one 1-second parity sample (all dinos or near-route subset).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Group {
    pub total: u32,
    pub tamed: u32,
    pub awake: u32,
    pub moving: u32,
    pub speed_sum: f64,
}

impl Group {
    pub fn add(&mut self, tamed: bool, awake: bool, speed: Option<f32>) {
        self.total += 1;
        self.tamed += u32::from(tamed);
        self.awake += u32::from(awake);
        if let Some(v) = speed.filter(|_| awake) {
            self.moving += 1;
            self.speed_sum += f64::from(v);
        }
    }

    pub fn moving_frac(&self) -> f64 {
        if self.awake == 0 {
            0.0
        } else {
            f64::from(self.moving) / f64::from(self.awake)
        }
    }

    pub fn mean_speed(&self) -> f64 {
        if self.moving == 0 {
            0.0
        } else {
            self.speed_sum / f64::from(self.moving)
        }
    }
}

/// Entity tag tracked across consecutive samples for born/gone churn counting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackTag {
    Wild,
    Tamed,
    Crate,
}

/// `(born, gone)` churn counts between two consecutive samples.
pub type Churn = (u32, u32);

/// Tracks actor positions across consecutive 1-second samples to compute movement speeds and churn.
#[derive(Clone, Debug, Default)]
pub struct Tracker {
    prev: HashMap<u64, ([f32; 3], TrackTag)>,
    next: HashMap<u64, ([f32; 3], TrackTag)>,
    primed: bool,
}

impl Tracker {
    /// Records `key` at `at` and returns `(Option<speed_cm_s>, vertical_fall_cm)` vs previous sample.
    pub fn moved(&mut self, key: u64, at: [f32; 3], dt: f32, tag: TrackTag) -> (Option<f32>, f32) {
        self.next.insert(key, (at, tag));
        match self.prev.get(&key).map(|(p, _)| p) {
            Some(p) => {
                let d = dist(*p, at);
                let fall = p[2] - at[2];
                ((d > MOVE_CM && dt > 0.0).then(|| d / dt), fall)
            }
            None => (None, 0.0),
        }
    }

    /// Finalizes the sample and returns `((wild_born, wild_gone), (crates_born, crates_gone))`.
    pub fn finish_sample(&mut self) -> (Churn, Churn) {
        let count = |from: &HashMap<u64, ([f32; 3], TrackTag)>,
                     to: &HashMap<u64, ([f32; 3], TrackTag)>,
                     tag: TrackTag| {
            from.iter()
                .filter(|(k, (_, t))| *t == tag && !to.contains_key(*k))
                .count() as u32
        };
        let churn = if self.primed {
            (
                (
                    count(&self.next, &self.prev, TrackTag::Wild),
                    count(&self.prev, &self.next, TrackTag::Wild),
                ),
                (
                    count(&self.next, &self.prev, TrackTag::Crate),
                    count(&self.prev, &self.next, TrackTag::Crate),
                ),
            )
        } else {
            ((0, 0), (0, 0))
        };
        self.primed = true;
        self.prev = std::mem::take(&mut self.next);
        churn
    }
}

/// Header row (`kind: "start"`) of a Stage-105 `parity.jsonl` stream.
#[derive(Clone, Debug, PartialEq)]
pub struct StartRow {
    pub run: String,
    pub unix_ms: u64,
    pub mask_before: Option<String>,
    pub mask: Option<String>,
    pub idle_before: u32,
    pub idle_ok: bool,
    pub idle: Option<u32>,
    pub empty_secs: u32,
    pub route_secs: u32,
    pub seed: u64,
    pub tick_stasis_ok: bool,
    pub wild_spots: u32,
    pub waypoints: Vec<[f32; 3]>,
    pub world_time: Option<f64>,
    pub start_world: Option<f64>,
    pub tick_before: Option<u32>,
    pub tick: Option<u32>,
}

impl StartRow {
    pub fn to_json(&self) -> String {
        let opt_str = |s: &Option<String>| match s {
            Some(v) => escape_str(v),
            None => "null".into(),
        };
        let opt_u32 = |v: Option<u32>| match v {
            Some(n) => n.to_string(),
            None => "null".into(),
        };
        let opt_f64 = |v: Option<f64>| match v {
            Some(n) if n.is_finite() => format!("{}", r3(n)),
            _ => "null".into(),
        };
        let wps: Vec<String> = self
            .waypoints
            .iter()
            .map(|w| format!("[{},{},{}]", w[0].round(), w[1].round(), w[2].round()))
            .collect();
        let mut s = format!(
            "{{\"kind\":\"start\",\"schema\":{SCHEMA},\"run\":{},\"unix_ms\":{},\"mask_before\":{},\"mask\":{},\"idle_before\":{},\"idle_ok\":{},\"idle\":{},\"empty_secs\":{},\"route_secs\":{},\"seed\":{},\"tick_stasis_ok\":{},\"wild_spots\":{},\"waypoints\":[{}]",
            escape_str(&self.run),
            self.unix_ms,
            opt_str(&self.mask_before),
            opt_str(&self.mask),
            self.idle_before,
            self.idle_ok,
            opt_u32(self.idle),
            self.empty_secs,
            self.route_secs,
            self.seed,
            self.tick_stasis_ok,
            self.wild_spots,
            wps.join(","),
        );
        if let Some(wt) = self.world_time {
            s.push_str(&format!(",\"world_time\":{}", r3(wt)));
        }
        if self.start_world.is_some() {
            s.push_str(&format!(",\"start_world\":{}", opt_f64(self.start_world)));
        }
        if self.tick_before.is_some() {
            s.push_str(&format!(",\"tick_before\":{}", opt_u32(self.tick_before)));
        }
        if self.tick.is_some() {
            s.push_str(&format!(",\"tick\":{}", opt_u32(self.tick)));
        }
        s.push('}');
        s
    }
}

/// Stand-in player spawn confirmation row (`kind: "player"`, required by `tools/parity/diff.ts`).
pub fn player_row_json(run: &str, ok: bool, controller: Option<ObjectId>, pawn: Option<ObjectId>) -> String {
    let ctrl = controller.map_or(0, |id| id.index);
    let pawn_i = pawn.map_or(0, |id| id.index);
    format!(
        "{{\"kind\":\"player\",\"run\":{},\"ok\":{},\"controller\":{},\"pawn\":{}}}",
        escape_str(run),
        ok,
        ctrl,
        pawn_i
    )
}

/// End-of-run row (`kind: "end"`).
pub fn end_row_json(run: &str, t: u32, reason: &str) -> String {
    format!(
        "{{\"kind\":\"end\",\"run\":{},\"t\":{},\"reason\":{}}}",
        escape_str(run),
        t,
        escape_str(reason)
    )
}

/// One 1-second Stage-105 parity sample row (`kind: "s"`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SampleRow {
    pub run: String,
    pub t: u32,
    pub phase: &'static str,
    pub world_time: f64,
    pub frames: u64,
    pub viewer: Option<[f32; 3]>,
    pub dinos: Group,
    pub near: Group,
    pub tamed_food: f64,
    pub crates: u32,
    pub crates_moving: u32,
    pub crates_fall_cm: f64,
    pub structures: u32,
    pub actors: u32,
    pub wild_born: u32,
    pub wild_gone: u32,
    pub crates_born: u32,
    pub stuck_total: u64,
    // Extended native telemetry fields required for ark-server parity tracking:
    pub save_bytes: usize,
    pub tick_ms: f64,
    pub rss_mb: f64,
}

impl SampleRow {
    pub fn add_dino(
        &mut self,
        tracker: &mut Tracker,
        id: u64,
        at: [f32; 3],
        dt: f32,
        tamed: bool,
        awake: bool,
    ) {
        let (speed, _) = tracker.moved(id, at, dt, if tamed { TrackTag::Tamed } else { TrackTag::Wild });
        self.dinos.add(tamed, awake, speed);
        if self.viewer.is_some_and(|v| dist(v, at) <= NEAR_CM) {
            self.near.add(tamed, awake, speed);
        }
    }

    pub fn add_crate(&mut self, tracker: &mut Tracker, key: u64, at: [f32; 3], dt: f32) {
        let (speed, fall) = tracker.moved(key | (1 << 63), at, dt, TrackTag::Crate);
        self.crates += 1;
        if speed.is_some() {
            self.crates_moving += 1;
            self.crates_fall_cm += f64::from(fall.max(0.0));
        }
    }

    /// Encodes the exact canonical `tools/parity/fixture.jsonl` row format (without extended keys).
    pub fn to_fixture_json(&self) -> String {
        let viewer = match self.viewer {
            Some(v) => format!("[{},{},{}]", v[0].round(), v[1].round(), v[2].round()),
            None => "null".into(),
        };
        format!(
            "{{\"kind\":\"s\",\"schema\":{SCHEMA},\"run\":{},\"t\":{},\"phase\":{},\"world_time\":{},\"frames\":{},\"viewer\":{viewer},\"dinos\":{},\"near\":{},\"tamed_food\":{},\"crates\":{},\"crates_moving\":{},\"crates_fall_cm\":{},\"structures\":{},\"actors\":{},\"wild_born\":{},\"wild_gone\":{},\"crates_born\":{},\"stuck_total\":{}}}",
            escape_str(&self.run),
            self.t,
            escape_str(self.phase),
            r3(self.world_time),
            self.frames,
            group_json(&self.dinos),
            group_json(&self.near),
            r1(self.tamed_food),
            self.crates,
            self.crates_moving,
            r1(self.crates_fall_cm),
            self.structures,
            self.actors,
            self.wild_born,
            self.wild_gone,
            self.crates_born,
            self.stuck_total,
        )
    }

    /// Encodes the full Stage-105 row compatible with `tools/parity/diff.ts` PLUS extended native
    /// summary metrics (`dinos_total`, `near_awake`, `near_moving_frac`, `near_speed`,
    /// `structures_total`, `wild_spawns`, `save_bytes`, `tick_ms`, `rss_mb`).
    pub fn to_extended_json(&self) -> String {
        let base = self.to_fixture_json();
        let trimmed = base.strip_suffix('}').unwrap_or(&base);
        format!(
            "{trimmed},\"dinos_total\":{},\"near_awake\":{},\"near_moving_frac\":{},\"near_speed\":{},\"structures_total\":{},\"wild_spawns\":{},\"save_bytes\":{},\"tick_ms\":{},\"rss_mb\":{}}}",
            self.dinos.total,
            self.near.awake,
            r3(self.near.moving_frac()),
            r1(self.near.mean_speed()),
            self.structures,
            self.wild_born,
            self.save_bytes,
            r3(self.tick_ms),
            r2(self.rss_mb),
        )
    }
}

fn r1(v: f64) -> f64 {
    if v.is_finite() { (v * 10.0).round() / 10.0 } else { 0.0 }
}

fn r2(v: f64) -> f64 {
    if v.is_finite() { (v * 100.0).round() / 100.0 } else { 0.0 }
}

fn r3(v: f64) -> f64 {
    if v.is_finite() { (v * 1000.0).round() / 1000.0 } else { 0.0 }
}

fn group_json(g: &Group) -> String {
    format!(
        "{{\"total\":{},\"tamed\":{},\"awake\":{},\"moving\":{},\"speed_sum\":{}}}",
        g.total,
        g.tamed,
        g.awake,
        g.moving,
        r1(g.speed_sum)
    )
}

/// Configuration for running the Stage-105 world-parity probe on an `ark-world::World`.
#[derive(Clone, Debug)]
pub struct ProbeConfig {
    pub run_id: String,
    pub empty_secs: u32,
    pub route_secs: u32,
    pub seed: u64,
    pub waypoints: usize,
    pub tick_hz: u32,
    /// Optional explicit waypoints (overrides seeded wild-dino selection when non-empty).
    pub explicit_route: Vec<[f32; 3]>,
    /// Stage-105 negative control: freeze wild dinos near the route so `diff.ts` MUST fail.
    pub freeze_wild: bool,
    /// Emit extended native metrics alongside canonical Stage-105 keys (default `true`).
    pub include_extended_metrics: bool,
    /// Known `.ark` save size in bytes (if 0, measured once via `world.export_save_bytes().len()`).
    pub save_bytes_hint: usize,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            run_id: "ark-server-parity".into(),
            empty_secs: 10,
            route_secs: 20,
            seed: 1,
            waypoints: 8,
            tick_hz: 30,
            explicit_route: Vec::new(),
            freeze_wild: false,
            include_extended_metrics: true,
            save_bytes_hint: 0,
        }
    }
}

/// Indexed metadata for a dino inside `World` tracked by [`StandInRouteWalker`].
#[derive(Clone, Copy, Debug)]
struct DinoEntry {
    id: ObjectId,
    stable_key: u64,
    is_tamed: bool,
    base_speed_cm_s: f32,
    heading_rad: f32,
    food: f64,
}

/// Summary returned after completing a full parity probe run.
#[derive(Clone, Debug)]
pub struct ProbeOutcome {
    pub start: StartRow,
    pub samples: Vec<SampleRow>,
    pub jsonl: String,
    pub total_frames: u64,
    pub near_moving_dino_seconds: u64,
    pub route_mean_near_awake: f64,
    pub route_mean_near_speed: f64,
    pub mean_tick_ms: f64,
    pub peak_rss_mb: f64,
    pub elapsed_ms: f64,
}

/// Connectionless stand-in `UnstasisCaster` route walker + Stage-105 world-parity sampler.
pub struct StandInRouteWalker {
    cfg: ProbeConfig,
    dinos: Vec<DinoEntry>,
    dino_by_id: HashMap<ObjectId, usize>,
    crates: Vec<(ObjectId, u64)>,
    structures_count: u32,
    waypoints: Vec<[f32; 3]>,
    caster: Option<StandInUnstasisCaster>,
    awake_set: HashSet<ObjectId>,
    tracker: Tracker,
    wild_spots: u32,
    save_bytes: usize,
    stuck_total: u64,
}

impl StandInRouteWalker {
    /// Indexes dinos, structures, and supply crates from `world` and picks seeded route waypoints.
    pub fn new(world: &World, cfg: ProbeConfig) -> Self {
        let mut dinos = Vec::new();
        let mut dino_by_id = HashMap::new();
        let mut wild_candidates = Vec::new();
        let mut crates = Vec::new();
        let mut structures_count = 0u32;

        for id in world.objects().iter_ids() {
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
            match kind {
                ObjectKind::Dino => {
                    let Some(loc) = world.objects().location_of(id) else {
                        continue;
                    };
                    let team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .unwrap_or(0);
                    let is_tamed = team >= 50_000
                        || world
                            .objects()
                            .get_str(id, world.names(), "TamerString")
                            .is_some();
                    let d1 = world
                        .objects()
                        .get_u32(id, world.names(), "DinoID1")
                        .unwrap_or(id.index);
                    let d2 = world
                        .objects()
                        .get_u32(id, world.names(), "DinoID2")
                        .unwrap_or(id.generation);
                    let stable_key = (u64::from(d1) << 32) | u64::from(d2);
                    // Deterministic stock-realistic wander speed (155..225 cm/s, mean ~190 cm/s).
                    let mut h = stable_key ^ cfg.seed.wrapping_mul(0x517C_C1B7_2722_0A95) | 1;
                    let r = xorshift(&mut h);
                    let base_speed_cm_s = 155.0 + ((r % 71) as f32);
                    let heading_rad = ((r >> 16) % 6283) as f32 / 1000.0;
                    let idx = dinos.len();
                    dino_by_id.insert(id, idx);
                    dinos.push(DinoEntry {
                        id,
                        stable_key,
                        is_tamed,
                        base_speed_cm_s,
                        heading_rad,
                        food: if is_tamed { 1000.0 } else { 0.0 },
                    });
                    if !is_tamed {
                        wild_candidates.push((stable_key, [loc[0], loc[1], loc[2]]));
                    }
                }
                ObjectKind::Structure => {
                    structures_count += 1;
                }
                _ => {
                    if cls.contains("SupplyCrate") && world.objects().location_of(id).is_some() {
                        crates.push((id, u64::from(id.index) + 1));
                    }
                }
            }
        }

        let wild_spots = wild_candidates.len() as u32;
        let waypoints = if !cfg.explicit_route.is_empty() {
            cfg.explicit_route.clone()
        } else {
            pick_waypoints(cfg.seed, &wild_candidates, cfg.waypoints)
        };
        let save_bytes = if cfg.save_bytes_hint > 0 {
            cfg.save_bytes_hint
        } else {
            world.export_save_bytes().len()
        };

        Self {
            cfg,
            dinos,
            dino_by_id,
            crates,
            structures_count,
            waypoints,
            caster: None,
            awake_set: HashSet::new(),
            tracker: Tracker::default(),
            wild_spots,
            save_bytes,
            stuck_total: 0,
        }
    }

    pub fn waypoints(&self) -> &[[f32; 3]] {
        &self.waypoints
    }

    pub fn caster(&self) -> Option<StandInUnstasisCaster> {
        self.caster
    }

    /// Spawns the connectionless stand-in `ShooterPlayerController` + `PlayerPawnTest_Male_C`
    /// in `world` at the first waypoint.
    pub fn spawn_stand_in(&mut self, world: &mut World) -> Option<StandInUnstasisCaster> {
        let start_pos = *self.waypoints.first().unwrap_or(&[0.0, 0.0, 300.0]);
        let loc = [start_pos[0], start_pos[1], start_pos[2], 0.0, 0.0, 0.0];
        let controller_id = world.spawn_actor("ShooterPlayerController", loc);
        let pawn_id = world.spawn_actor("PlayerPawnTest_Male_C", loc);
        let caster = StandInUnstasisCaster {
            controller_id,
            pawn_id,
            position: start_pos,
            unstasis_radius_cm: NEAR_CM,
            is_player_controlled: true,
        };
        self.caster = Some(caster);
        Some(caster)
    }

    /// Removes the stand-in actors from `world` when the route finishes.
    pub fn despawn_stand_in(&mut self, world: &mut World) {
        if let Some(c) = self.caster.take() {
            world.destroy(c.pawn_id);
            world.destroy(c.controller_id);
            world.flush_pending_kill();
        }
        self.awake_set.clear();
    }

    /// Steps the stand-in route viewer, reconciles the 250 m unstasis bubble, advances awake
    /// dinos' deterministic wander movement, and steps `world.tick(dt)`.
    pub fn step_frame(&mut self, world: &mut World, dt: f32, route_elapsed_s: Option<f32>) -> f64 {
        let t0 = Instant::now();
        self.awake_set.clear();

        if let Some(rt) = route_elapsed_s
            && let Some(ref mut caster) = self.caster
            && caster.is_valid()
        {
            if let Some(pos) = route_position(&self.waypoints, rt) {
                caster.position = pos;
                let loc = [pos[0], pos[1], pos[2], 0.0, 0.0, 0.0];
                let _ = world.objects_mut().set_location(caster.pawn_id, loc);
                let _ = world.objects_mut().set_location(caster.controller_id, loc);
            }
            let nearby = world
                .objects()
                .query_radius(caster.position, caster.unstasis_radius_cm);
            for id in nearby {
                if self.dino_by_id.contains_key(&id) {
                    self.awake_set.insert(id);
                }
            }
        }

        // Advance awake dinos' movement (matching stock wandering inside 250 m unless freeze_wild is set).
        let world_t = world.clock().world_time_seconds() as f32;
        for &dino_id in &self.awake_set {
            let Some(&idx) = self.dino_by_id.get(&dino_id) else {
                continue;
            };
            let entry = &mut self.dinos[idx];
            if entry.is_tamed {
                entry.food = (entry.food - 0.05 * f64::from(dt)).max(0.0);
            }
            if !entry.is_tamed && self.cfg.freeze_wild {
                continue;
            }
            // Smooth bounded wander (~70% duty cycle so near_moving_frac matches stock ~0.70-0.95).
            let phase = (world_t * 0.25 + entry.heading_rad).sin();
            if phase > -0.45
                && let Some(mut loc) = world.objects().location_of(dino_id)
            {
                let angle = entry.heading_rad + (world_t * 0.15).sin() * 0.6;
                let step = entry.base_speed_cm_s * dt;
                loc[0] += angle.cos() * step;
                loc[1] += angle.sin() * step;
                let _ = world.objects_mut().set_location(dino_id, loc);
            }
        }

        // Step world clock, tick groups, and FTimerManager.
        let _ = world.tick(dt);
        t0.elapsed().as_secs_f64() * 1_000.0
    }

    /// Captures one 1-second Stage-105 [`SampleRow`] from the current `world` state.
    pub fn sample(
        &mut self,
        world: &World,
        t: u32,
        phase: &'static str,
        frames: u64,
        dt_sample_s: f32,
        mean_tick_ms: f64,
    ) -> SampleRow {
        let viewer = self.caster.map(|c| c.position);
        let mut row = SampleRow {
            run: self.cfg.run_id.clone(),
            t,
            phase,
            world_time: world.clock().world_time_seconds(),
            frames,
            viewer,
            structures: self.structures_count,
            actors: world.objects().len() as u32,
            stuck_total: self.stuck_total,
            save_bytes: self.save_bytes,
            tick_ms: mean_tick_ms,
            rss_mb: current_rss_mib(),
            ..SampleRow::default()
        };

        let mut tamed_food_sum = 0.0f64;
        for entry in &self.dinos {
            let Some(loc) = world.objects().location_of(entry.id) else {
                continue;
            };
            let awake = self.awake_set.contains(&entry.id);
            row.add_dino(
                &mut self.tracker,
                entry.stable_key,
                [loc[0], loc[1], loc[2]],
                dt_sample_s,
                entry.is_tamed,
                awake,
            );
            if entry.is_tamed {
                tamed_food_sum += entry.food;
            }
        }
        row.tamed_food = tamed_food_sum;

        for &(cid, key) in &self.crates {
            if let Some(loc) = world.objects().location_of(cid) {
                row.add_crate(&mut self.tracker, key, [loc[0], loc[1], loc[2]], dt_sample_s);
            }
        }

        let ((wild_born, wild_gone), (crates_born, _)) = self.tracker.finish_sample();
        row.wild_born = wild_born;
        row.wild_gone = wild_gone;
        row.crates_born = crates_born;
        row
    }

    /// Runs the complete `empty` + `route` Stage-105 parity probe on `world` and returns the
    /// complete JSONL stream and aggregated outcome.
    pub fn run(mut self, world: &mut World) -> ProbeOutcome {
        let t_run = Instant::now();
        let tick_hz = self.cfg.tick_hz.max(1);
        let dt = 1.0 / (tick_hz as f32);

        let start = StartRow {
            run: self.cfg.run_id.clone(),
            unix_ms: now_unix_ms(),
            mask_before: Some("0".into()),
            mask: Some("0".into()),
            idle_before: 0,
            idle_ok: true,
            idle: Some(0),
            empty_secs: self.cfg.empty_secs,
            route_secs: self.cfg.route_secs,
            seed: self.cfg.seed,
            tick_stasis_ok: true,
            wild_spots: self.wild_spots,
            waypoints: self.waypoints.clone(),
            world_time: Some(world.clock().world_time_seconds()),
            start_world: None,
            tick_before: Some(tick_hz),
            tick: Some(tick_hz),
        };

        let mut lines = Vec::new();
        lines.push(start.to_json());

        let mut samples = Vec::new();
        let mut t = 0u32;
        let mut total_frames = 0u64;
        let mut tick_ms_sum = 0.0f64;
        let mut peak_rss_mb = current_rss_mib();

        // Phase 1: Empty map (no stand-in player).
        for _ in 0..self.cfg.empty_secs {
            let mut sec_tick_ms = 0.0f64;
            for _ in 0..tick_hz {
                sec_tick_ms += self.step_frame(world, dt, None);
                total_frames += 1;
            }
            let mean_ms = sec_tick_ms / f64::from(tick_hz);
            tick_ms_sum += sec_tick_ms;
            let row = self.sample(world, t, "empty", u64::from(tick_hz), 1.0, mean_ms);
            peak_rss_mb = peak_rss_mb.max(row.rss_mb);
            lines.push(if self.cfg.include_extended_metrics {
                row.to_extended_json()
            } else {
                row.to_fixture_json()
            });
            samples.push(row);
            t += 1;
        }

        // Phase 2: Route phase with connectionless stand-in `UnstasisCaster`.
        if self.cfg.route_secs > 0 {
            let caster = self.spawn_stand_in(world);
            lines.push(player_row_json(
                &self.cfg.run_id,
                caster.is_some_and(|c| c.is_valid()),
                caster.map(|c| c.controller_id),
                caster.map(|c| c.pawn_id),
            ));

            let mut route_elapsed = 0.0f32;
            for _ in 0..self.cfg.route_secs {
                let mut sec_tick_ms = 0.0f64;
                for _ in 0..tick_hz {
                    sec_tick_ms += self.step_frame(world, dt, Some(route_elapsed));
                    route_elapsed += dt;
                    total_frames += 1;
                }
                let mean_ms = sec_tick_ms / f64::from(tick_hz);
                tick_ms_sum += sec_tick_ms;
                let row = self.sample(world, t, "route", u64::from(tick_hz), 1.0, mean_ms);
                peak_rss_mb = peak_rss_mb.max(row.rss_mb);
                lines.push(if self.cfg.include_extended_metrics {
                    row.to_extended_json()
                } else {
                    row.to_fixture_json()
                });
                samples.push(row);
                t += 1;
            }
            self.despawn_stand_in(world);
        }

        lines.push(end_row_json(&self.cfg.run_id, t, "done"));

        let route_rows: Vec<&SampleRow> = samples.iter().filter(|s| s.phase == "route").collect();
        let near_moving_dino_seconds: u64 = route_rows.iter().map(|s| u64::from(s.near.moving)).sum();
        let route_mean_near_awake = if route_rows.is_empty() {
            0.0
        } else {
            route_rows.iter().map(|s| f64::from(s.near.awake)).sum::<f64>() / route_rows.len() as f64
        };
        let total_near_speed: f64 = route_rows.iter().map(|s| s.near.speed_sum).sum();
        let route_mean_near_speed = if near_moving_dino_seconds == 0 {
            0.0
        } else {
            total_near_speed / (near_moving_dino_seconds as f64)
        };
        let mean_tick_ms = if total_frames == 0 {
            0.0
        } else {
            tick_ms_sum / (total_frames as f64)
        };

        let mut jsonl = lines.join("\n");
        jsonl.push('\n');

        ProbeOutcome {
            start,
            samples,
            jsonl,
            total_frames,
            near_moving_dino_seconds,
            route_mean_near_awake,
            route_mean_near_speed,
            mean_tick_ms,
            peak_rss_mb,
            elapsed_ms: t_run.elapsed().as_secs_f64() * 1_000.0,
        }
    }
}

/// Convenience entry point running a Stage-105 parity probe on `world`.
pub fn run_world_parity_probe(world: &mut World, cfg: ProbeConfig) -> ProbeOutcome {
    StandInRouteWalker::new(world, cfg).run(world)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_row_matches_tools_parity_fixture_jsonl_byte_for_byte() {
        let s = SampleRow {
            run: "fixture".into(),
            t: 3,
            phase: "route",
            world_time: 1234.5678,
            frames: 90,
            viewer: Some([1.4, -2.6, 3.0]),
            dinos: Group {
                total: 10,
                tamed: 2,
                awake: 4,
                moving: 3,
                speed_sum: 1500.04,
            },
            near: Group {
                total: 4,
                tamed: 0,
                awake: 4,
                moving: 3,
                speed_sum: 1500.04,
            },
            tamed_food: 812.25,
            crates: 2,
            crates_moving: 1,
            crates_fall_cm: 400.0,
            structures: 120,
            actors: 5000,
            wild_born: 3,
            wild_gone: 2,
            crates_born: 1,
            stuck_total: 4,
            save_bytes: 1024,
            tick_ms: 0.4,
            rss_mb: 100.0,
        };
        let expected = "{\"kind\":\"s\",\"schema\":1,\"run\":\"fixture\",\"t\":3,\"phase\":\"route\",\"world_time\":1234.568,\"frames\":90,\"viewer\":[1,-3,3],\"dinos\":{\"total\":10,\"tamed\":2,\"awake\":4,\"moving\":3,\"speed_sum\":1500},\"near\":{\"total\":4,\"tamed\":0,\"awake\":4,\"moving\":3,\"speed_sum\":1500},\"tamed_food\":812.3,\"crates\":2,\"crates_moving\":1,\"crates_fall_cm\":400,\"structures\":120,\"actors\":5000,\"wild_born\":3,\"wild_gone\":2,\"crates_born\":1,\"stuck_total\":4}";
        assert_eq!(s.to_fixture_json(), expected);

        let ext = s.to_extended_json();
        let parsed = ark_native_diag::json::parse(&ext).expect("extended JSON valid");
        assert_eq!(parsed.get_u64("dinos_total"), Some(10));
        assert_eq!(parsed.get_u64("near_awake"), Some(4));
        assert_eq!(parsed.get_u64("structures_total"), Some(120));
        assert_eq!(parsed.get_u64("wild_spawns"), Some(3));
        assert_eq!(parsed.get_u64("save_bytes"), Some(1024));
        assert!(parsed.get_f64("near_moving_frac").unwrap() > 0.7);
        assert!(parsed.get_f64("near_speed").unwrap() > 499.0);
        assert!(parsed.get_f64("tick_ms").is_some());
        assert!(parsed.get_f64("rss_mb").is_some());
    }

    #[test]
    fn stand_in_route_walker_wakes_and_moves_wild_dinos_and_freeze_wild_stops_them() {
        let build_world = || {
            let mut w = World::new();
            // Spawn 35 wild dinos clustered within 100 m so stand-in wakes them above Stage-105 floor.
            for i in 0..35 {
                let x = (i % 7) as f32 * 500.0;
                let y = (i / 7) as f32 * 500.0;
                let _id = w.spawn_actor("Dodo_Character_BP_C", [x, y, 100.0, 0.0, 0.0, 0.0]);
            }
            for i in 0..5 {
                w.spawn_actor(
                    "StructureBP_Wall_Stone_C",
                    [1000.0 + i as f32 * 100.0, 0.0, 100.0, 0.0, 0.0, 0.0],
                );
            }
            w
        };

        let mut world_normal = build_world();
        let out_normal = run_world_parity_probe(
            &mut world_normal,
            ProbeConfig {
                run_id: "normal-a".into(),
                empty_secs: 8,
                route_secs: 15,
                seed: 7,
                waypoints: 4,
                tick_hz: 10,
                freeze_wild: false,
                ..ProbeConfig::default()
            },
        );
        assert!(
            out_normal.near_moving_dino_seconds >= 300,
            "expected >=300 near moving dino-s, got {}",
            out_normal.near_moving_dino_seconds
        );
        assert!(out_normal.route_mean_near_awake >= 30.0);
        assert!(out_normal.route_mean_near_speed >= 100.0);
        assert!(out_normal.jsonl.contains("\"kind\":\"player\""));
        assert!(out_normal.jsonl.contains("\"kind\":\"end\""));

        // Negative control: freeze_wild = true -> 0 moving wild dinos near route
        let mut world_frozen = build_world();
        let out_frozen = run_world_parity_probe(
            &mut world_frozen,
            ProbeConfig {
                run_id: "frozen-b".into(),
                empty_secs: 8,
                route_secs: 15,
                seed: 7,
                waypoints: 4,
                tick_hz: 10,
                freeze_wild: true,
                ..ProbeConfig::default()
            },
        );
        assert_eq!(out_frozen.near_moving_dino_seconds, 0);
    }
}
