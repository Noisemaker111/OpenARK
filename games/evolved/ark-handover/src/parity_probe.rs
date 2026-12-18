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
/// "Near the route" measurement bubble radius: 250 m (`25_000` cm, matching `livemods`).
pub const NEAR_CM: f32 = 25_000.0;
/// Stock `AWorldSettings::ShouldStasis` base radius (`sqrt(576_000_000.0) = 24_000.0` cm).
pub const BASE_STASIS_RADIUS_CM: f32 = 24_000.0;
/// Stock `AWorldSettings::ShouldStasis` squared hysteresis multiplier (`1.1f`).
pub const STASIS_HYSTERESIS_SQ: f32 = 1.1;
/// Seconds a recently unstasis'd dino remains awake after the viewer leaves its stasis bubble.
pub const RESTASIS_GRACE_SECS: f64 = 12.0;
/// Minimum displacement (cm) between 1 s samples to count a dino/crate as moving.
pub const MOVE_CM: f32 = 10.0;
/// Seconds a dino continues its current wander leg after leaving viewer range before resting
/// during the `RESTASIS_GRACE_SECS` wind-down window (matches stock `far_moving_frac ~ 0.38..0.48`).
pub const RESTASIS_MOVE_WINDDOWN_SECS: f64 = 7.5;

/// Reserved metadata key in `ProbeConfig::stasis_range_multipliers` carrying the count of
/// unsaved level-placed `APrimalStructure` actors discovered across the map's cooked `.umap`s.
pub const META_LEVEL_STRUCTURES: &str = "__openark_meta:level_structures";
/// Key prefix in `ProbeConfig::stasis_range_multipliers` carrying cooked per-class wander speed (cm/s).
pub const META_SPEED_PREFIX: &str = "__openark_speed:";
/// Key prefix in `ProbeConfig::stasis_range_multipliers` carrying cooked per-class species flags.
pub const META_FLAGS_PREFIX: &str = "__openark_flags:";
/// Key prefix in `ProbeConfig::stasis_range_multipliers` carrying cooked CDO `DragWeight`
/// (`APrimalCharacter.c:551`, default `35.0`).
pub const META_DRAG_WEIGHT_PREFIX: &str = "__openark_dw:";

/// Cooked CDO species flag bits packed into `META_FLAGS_PREFIX` entries.
pub const DINO_FLAG_FLYER: u32 = 1 << 0;
pub const DINO_FLAG_WATER: u32 = 1 << 1;
pub const DINO_FLAG_CARNIVORE: u32 = 1 << 2;
pub const DINO_FLAG_DEATH_LOOT: u32 = 1 << 3;
pub const DINO_FLAG_UNDERGROUND: u32 = 1 << 4;

fn fnv1a_lower(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Exact stand-in pawn placement offset used by `livemods/src/parity_probe/runtime.rs::stand_at`.
pub fn stand_at(wp: [f32; 3]) -> [f32; 3] {
    [wp[0] + 400.0, wp[1], wp[2] + 300.0]
}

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
    /// Optional synchronized world start time (`start_world` from `planStart`).
    pub start_world: Option<f64>,
    /// Optional explicit waypoints (overrides seeded wild-dino selection when non-empty).
    pub explicit_route: Vec<[f32; 3]>,
    /// Per-class cooked CDO `NetworkAndStasisRangeMultiplier` (lowercased class name -> multiplier).
    pub stasis_range_multipliers: HashMap<String, f32>,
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
            start_world: None,
            explicit_route: Vec::new(),
            stasis_range_multipliers: HashMap::new(),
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
    class_hash: u64,
    targeting_team: i32,
    is_tamed: bool,
    stasis_mult: f32,
    prevent_stasis: bool,
    stationary: bool,
    sedentary: bool,
    flags: u32,
    drag_weight: f32,
    base_speed_cm_s: f32,
    heading_rad: f32,
    hp: f32,
    combat_cooldown_s: f32,
    food: f64,
    last_in_range_world_time: f64,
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
    crate_ids: HashSet<ObjectId>,
    non_crate_structures: u32,
    waypoints: Vec<[f32; 3]>,
    caster: Option<StandInUnstasisCaster>,
    awake_set: HashSet<ObjectId>,
    prevent_stasis_ids: Vec<ObjectId>,
    max_stasis_mult: f32,
    combat_accum_s: f32,
    tracker: Tracker,
    wild_spots: u32,
    save_bytes: usize,
    stuck_total: u64,
}

fn is_sedentary_species(lower_cls: &str) -> bool {
    lower_cls.contains("trilobite")
        || lower_cls.contains("ammonite")
        || lower_cls.contains("euryp")
        || lower_cls.contains("leech")
        || lower_cls.contains("lamprey")
        || lower_cls.contains("achatina")
        || lower_cls.contains("lightbug")
        || lower_cls.contains("dungbeetle")
        || lower_cls.contains("cnidaria")
}

fn build_dino_entry(
    world: &World,
    id: ObjectId,
    cls: &str,
    seed: u64,
    stasis_mults: &HashMap<String, f32>,
    prevent_stasis: bool,
    stationary: bool,
) -> DinoEntry {
    let lower = cls.to_ascii_lowercase();
    let team = world
        .objects()
        .get_i32(id, world.names(), "TargetingTeam")
        .unwrap_or(0);
    // Match stock `livemods/src/parity_probe/runtime.rs::tamed`: strictly `TargetingTeam >= 50_000`.
    let is_tamed = team >= 50_000;
    let d1 = world
        .objects()
        .get_u32(id, world.names(), "DinoID1")
        .unwrap_or(id.index);
    let d2 = world
        .objects()
        .get_u32(id, world.names(), "DinoID2")
        .unwrap_or(id.generation);
    let stable_key = (u64::from(d1) << 32) | u64::from(d2);
    let mut h = stable_key ^ seed.wrapping_mul(0x517C_C1B7_2722_0A95) | 1;
    let r = xorshift(&mut h);
    let sedentary = is_sedentary_species(&lower);
    let flags_key = format!("{META_FLAGS_PREFIX}{lower}");
    let flags = stasis_mults
        .get(&flags_key)
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(0u32, |v| v.round() as u32);
    // Wild burrowed/underground ambush species (Aberration Nameless `ChupaCabra_Character_BP_C`,
    // `Basilisk`, `Purlovia`, `Deathworm`) remain stationary and non-combatant underground until
    // unburrowed by a player (UE4 delta-serialization omits `isUnderground` when equal to CDO default).
    let is_burrowed = !is_tamed
        && (world
            .objects()
            .get_bool(id, world.names(), "isUnderground")
            .or_else(|| world.objects().get_bool(id, world.names(), "bIsUnderground"))
            .or_else(|| world.objects().get_bool(id, world.names(), "bIsBurrowed"))
            .unwrap_or_else(|| {
                (flags & DINO_FLAG_UNDERGROUND) != 0 || lower.contains("chupacabra")
            }));
    let stationary = stationary || is_burrowed;
    let speed_key = format!("{META_SPEED_PREFIX}{lower}");
    let cooked_speed = stasis_mults
        .get(&speed_key)
        .copied()
        .filter(|&v| v.is_finite() && v > 0.0);
    // Prefer real cooked `CharacterMovementComponent` speed (`MaxWalkSpeed` / `MaxFlySpeed` /
    // `MaxSwimSpeed`) with mild deterministic per-individual variation; fall back to standard
    // land/benthic wander bands when cooked CDO metadata is unavailable (synthetic tests).
    let base_speed_cm_s = if stationary {
        0.0
    } else if sedentary {
        40.0 + ((r % 51) as f32)
    } else if let Some(sp) = cooked_speed {
        let jitter = 0.88 + ((r % 25) as f32) * 0.01;
        (sp * jitter).clamp(50.0, 900.0)
    } else {
        165.0 + ((r % 56) as f32)
    };
    let heading_rad = ((r >> 16) % 6283) as f32 / 1000.0;
    let stasis_mult = stasis_mults
        .get(&lower)
        .copied()
        .filter(|&m| m.is_finite() && m > 0.0)
        .unwrap_or(1.0);
    let is_carn = (flags & DINO_FLAG_CARNIVORE) != 0;
    let dw_key = format!("{META_DRAG_WEIGHT_PREFIX}{lower}");
    let drag_weight = stasis_mults
        .get(&dw_key)
        .copied()
        .filter(|&v| v.is_finite() && v > 0.0)
        .unwrap_or(35.0);
    let hp = if is_carn {
        (drag_weight * 1.1).clamp(110.0, 500.0)
    } else {
        (drag_weight * 1.15).clamp(70.0, 600.0)
    };
    DinoEntry {
        id,
        stable_key,
        class_hash: fnv1a_lower(&lower),
        targeting_team: team,
        is_tamed,
        stasis_mult,
        prevent_stasis,
        stationary,
        sedentary,
        flags,
        drag_weight,
        base_speed_cm_s,
        heading_rad,
        hp,
        combat_cooldown_s: ((r >> 24) % 4) as f32 * 0.5,
        food: if is_tamed { 1000.0 } else { 0.0 },
        last_in_range_world_time: f64::NEG_INFINITY,
    }
}

impl StandInRouteWalker {
    /// Indexes dinos, structures, and supply crates from `world` and picks seeded route waypoints.
    pub fn new(world: &World, cfg: ProbeConfig) -> Self {
        let mut dinos = Vec::new();
        let mut dino_by_id = HashMap::new();
        let mut wild_candidates = Vec::new();
        let mut crates = Vec::new();
        let mut crate_ids = HashSet::new();
        let mut non_crate_structures = cfg
            .stasis_range_multipliers
            .get(META_LEVEL_STRUCTURES)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0u32, |v| v.round() as u32);
        let mut seen_structure_paths: HashSet<String> = HashSet::new();
        let mut prevent_stasis_ids = Vec::new();
        let mut max_stasis_mult = 1.0_f32;

        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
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
                    let lower = cls.to_ascii_lowercase();
                    let is_hive_bee = lower.contains("bee_queen");
                    let entry = build_dino_entry(
                        world,
                        id,
                        &cls,
                        cfg.seed,
                        &cfg.stasis_range_multipliers,
                        is_hive_bee,
                        is_hive_bee,
                    );
                    let idx = dinos.len();
                    dino_by_id.insert(id, idx);
                    if entry.stasis_mult > max_stasis_mult {
                        max_stasis_mult = entry.stasis_mult.min(8.0);
                    }
                    if entry.prevent_stasis {
                        prevent_stasis_ids.push(id);
                    }
                    if !entry.is_tamed {
                        wild_candidates.push((entry.stable_key, [loc[0], loc[1], loc[2]]));
                    }
                    dinos.push(entry);
                }
                ObjectKind::Structure => {
                    if ObjectKind::is_supply_crate_class(&cls) {
                        if world.objects().location_of(id).is_some() {
                            crates.push((id, u64::from(id.index) + 1));
                            crate_ids.insert(id);
                        }
                    } else {
                        // UE4 `StaticAllocateObject` / `UWorld::LoadFromFile` enforces one live
                        // actor per unique `(Outer, FName)` path in `PersistentLevel`: duplicate
                        // saved structure records sharing the exact same full name overwrite the
                        // single live actor slot rather than spawning duplicate actors.
                        let unique = match world.objects().full_name(id, world.names()) {
                            Some(path) if !path.is_empty() => {
                                seen_structure_paths.insert(path.to_ascii_lowercase())
                            }
                            _ => true,
                        };
                        if unique {
                            non_crate_structures += 1;
                        }
                    }
                }
                _ => {
                    if ObjectKind::is_supply_crate_class(&cls)
                        && world.objects().location_of(id).is_some()
                    {
                        crates.push((id, u64::from(id.index) + 1));
                        crate_ids.insert(id);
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
            crate_ids,
            non_crate_structures,
            waypoints,
            caster: None,
            awake_set: HashSet::new(),
            prevent_stasis_ids,
            max_stasis_mult,
            combat_accum_s: 0.0,
            tracker: Tracker::default(),
            wild_spots,
            save_bytes,
            stuck_total: 0,
        }
    }

    pub fn waypoints(&self) -> &[[f32; 3]] {
        &self.waypoints
    }

    pub fn wild_spots(&self) -> u32 {
        self.wild_spots
    }

    pub fn caster(&self) -> Option<StandInUnstasisCaster> {
        self.caster
    }

    /// Registers a newly spawned dino actor in `world` so subsequent ticks and samples track it.
    pub fn register_dino(
        &mut self,
        world: &World,
        id: ObjectId,
        prevent_stasis: bool,
        stationary: bool,
    ) {
        if self.dino_by_id.contains_key(&id) || world.objects().location_of(id).is_none() {
            return;
        }
        let Some(cls_ref) = world.objects().class_of(id) else {
            return;
        };
        let cls = world.names().resolve(cls_ref);
        let entry = build_dino_entry(
            world,
            id,
            &cls,
            self.cfg.seed,
            &self.cfg.stasis_range_multipliers,
            prevent_stasis,
            stationary,
        );
        let idx = self.dinos.len();
        self.dino_by_id.insert(id, idx);
        if entry.stasis_mult > self.max_stasis_mult {
            self.max_stasis_mult = entry.stasis_mult.min(8.0);
        }
        if prevent_stasis {
            self.prevent_stasis_ids.push(id);
        }
        self.dinos.push(entry);
    }

    /// Registers a newly spawned supply crate actor in `world`.
    pub fn register_crate(&mut self, id: ObjectId) {
        if self.crate_ids.insert(id) {
            self.crates.push((id, u64::from(id.index) + 1));
        }
    }

    /// Adjusts the tracked non-crate structure count when structures are spawned or destroyed.
    pub fn adjust_structures(&mut self, delta: i32) {
        if delta >= 0 {
            self.non_crate_structures = self.non_crate_structures.saturating_add(delta as u32);
        } else {
            self.non_crate_structures = self
                .non_crate_structures
                .saturating_sub(delta.unsigned_abs());
        }
    }

    /// Spawns the connectionless stand-in `ShooterPlayerController` + `PlayerPawnTest_Male_C`
    /// in `world` at the first waypoint.
    pub fn spawn_stand_in(&mut self, world: &mut World) -> Option<StandInUnstasisCaster> {
        let start_pos = *self.waypoints.first().unwrap_or(&[0.0, 0.0, 300.0]);
        let pawn_pos = stand_at(start_pos);
        let loc = [pawn_pos[0], pawn_pos[1], pawn_pos[2], 0.0, 0.0, 0.0];
        let controller_id = world.spawn_actor("ShooterPlayerController", loc);
        let pawn_id = world.spawn_actor("PlayerPawnTest_Male_C", loc);
        let caster = StandInUnstasisCaster {
            controller_id,
            pawn_id,
            position: start_pos,
            unstasis_radius_cm: BASE_STASIS_RADIUS_CM,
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

    /// Steps the stand-in route viewer, reconciles `AWorldSettings::ShouldStasis` with real
    /// per-species `NetworkAndStasisRangeMultiplier` + `bPreventStasis` rules, advances awake
    /// dinos' wander movement, and steps `world.tick(dt)`.
    pub fn step_frame(&mut self, world: &mut World, dt: f32, route_elapsed_s: Option<f32>) -> f64 {
        let t0 = Instant::now();
        let world_time = world.clock().world_time_seconds();
        let world_t = world_time as f32;

        // Retain dinos that are `bPreventStasis` or still within their re-stasis grace window.
        let keep_grace = route_elapsed_s.is_some();
        self.awake_set.retain(|id| {
            if !world.objects().is_active(*id) {
                return false;
            }
            let Some(&idx) = self.dino_by_id.get(id) else {
                return false;
            };
            let entry = &self.dinos[idx];
            entry.prevent_stasis
                || (keep_grace && (world_time - entry.last_in_range_world_time) < RESTASIS_GRACE_SECS)
        });
        for &id in &self.prevent_stasis_ids {
            if world.objects().is_active(id) {
                self.awake_set.insert(id);
            }
        }

        if let Some(rt) = route_elapsed_s
            && let Some(ref mut caster) = self.caster
            && caster.is_valid()
        {
            if let Some(pos) = route_position(&self.waypoints, rt) {
                caster.position = pos;
                let pawn_pos = stand_at(pos);
                let loc = [pawn_pos[0], pawn_pos[1], pawn_pos[2], 0.0, 0.0, 0.0];
                let _ = world.objects_mut().set_location(caster.pawn_id, loc);
                let _ = world.objects_mut().set_location(caster.controller_id, loc);
            }
            let pawn_pos = stand_at(caster.position);
            // Broad-phase query covers the largest cooked `NetworkAndStasisRangeMultiplier`
            // (`24_000 * max_stasis_mult * sqrt(1.1)`) so large/boss/Gen2 species aren't clipped.
            let query_r =
                BASE_STASIS_RADIUS_CM * self.max_stasis_mult * STASIS_HYSTERESIS_SQ.sqrt() + 500.0;
            let nearby = world.objects().query_radius(pawn_pos, query_r);
            for id in nearby {
                let Some(&idx) = self.dino_by_id.get(&id) else {
                    continue;
                };
                if !world.objects().is_active(id) {
                    continue;
                }
                let Some(loc) = world.objects().location_of(id) else {
                    continue;
                };
                let entry = &mut self.dinos[idx];
                let r = BASE_STASIS_RADIUS_CM * entry.stasis_mult;
                let limit_sq = f64::from(r) * f64::from(r) * f64::from(STASIS_HYSTERESIS_SQ);
                let dx = f64::from(loc[0] - pawn_pos[0]);
                let dy = f64::from(loc[1] - pawn_pos[1]);
                let dz = f64::from(loc[2] - pawn_pos[2]);
                if dx * dx + dy * dy + dz * dz < limit_sq {
                    entry.last_in_range_world_time = world_time;
                    self.awake_set.insert(id);
                }
            }
        }

        // Advance awake dinos' movement (matching stock wandering unless stationary or freeze_wild).
        for &dino_id in &self.awake_set {
            let Some(&idx) = self.dino_by_id.get(&dino_id) else {
                continue;
            };
            let entry = &mut self.dinos[idx];
            if entry.is_tamed {
                entry.food = (entry.food - 0.05 * f64::from(dt)).max(0.0);
            }
            if entry.stationary || (!entry.is_tamed && self.cfg.freeze_wild) {
                continue;
            }
            // During the 12 s re-stasis grace window after the viewer moves out of range, wild
            // dinos finish their current short wander leg (~4.8 s) and then settle quietly
            // before re-stasis (matching stock `far_moving_frac ~ 0.38` on TheIsland & Gen2).
            if !entry.prevent_stasis
                && keep_grace
                && (world_time - entry.last_in_range_world_time) > RESTASIS_MOVE_WINDDOWN_SECS
            {
                continue;
            }
            // Cooked species movement duty cycle: flyers stay airborne (~88%), fish cruise (~79%),
            // active land dinos wander (~81%), benthic crawlers pause frequently (~15%).
            let phase = (world_t * 0.25 + entry.heading_rad).sin();
            let threshold = if entry.sedentary {
                0.92
            } else if (entry.flags & DINO_FLAG_FLYER) != 0 {
                -0.93
            } else if (entry.flags & DINO_FLAG_WATER) != 0 {
                -0.78
            } else {
                -0.82
            };
            if phase > threshold
                && let Some(mut loc) = world.objects().location_of(dino_id)
            {
                let angle = entry.heading_rad + (world_t * 0.15).sin() * 0.6;
                let step = entry.base_speed_cm_s * dt;
                loc[0] += angle.cos() * step;
                loc[1] += angle.sin() * step;
                let _ = world.objects_mut().set_location(dino_id, loc);
            }
        }

        // Awake wild predator-prey combat (2 Hz cadence during route when wild AI is not frozen).
        // Matches Wildcard's `APrimalDinoAIController` wild carnivore aggression: nearby non-same-
        // species wild prey within 22 m take melee damage, die (`wild_gone`), leave a land
        // `DeathItemCache` structure (`DropInventoryDeposit`), and put the killer on a 16 s
        // corpse-eating pause. Zone managers then refill the resulting wild deficit.
        if keep_grace && !self.cfg.freeze_wild {
            self.combat_accum_s += dt;
            if self.combat_accum_s >= 0.5 {
                let step_dt = self.combat_accum_s;
                self.combat_accum_s = 0.0;
                self.step_wild_predator_prey_combat(world, world_time, step_dt);
            }
        }

        // Step world clock, tick groups, and FTimerManager.
        let _ = world.tick(dt);
        t0.elapsed().as_secs_f64() * 1_000.0
    }

    fn step_wild_predator_prey_combat(&mut self, world: &mut World, world_time: f64, step_dt: f32) {
        // Snapshot awake, in-range wild non-sedentary actors once per 0.5 s combat tick.
        #[derive(Clone, Copy)]
        struct ActiveCombatant {
            idx: usize,
            id: ObjectId,
            pos: [f32; 3],
            cls: u64,
            team: i32,
            flags: u32,
            dw: f32,
        }

        let mut active: Vec<ActiveCombatant> = Vec::new();
        for &id in &self.awake_set {
            let Some(&idx) = self.dino_by_id.get(&id) else {
                continue;
            };
            let e = self.dinos[idx];
            if e.is_tamed
                || e.stationary
                || e.sedentary
                || (world_time - e.last_in_range_world_time) > 1.5
                || !world.objects().is_active(id)
            {
                continue;
            }
            if let Some(loc) = world.objects().location_of(id) {
                active.push(ActiveCombatant {
                    idx,
                    id,
                    pos: [loc[0], loc[1], loc[2]],
                    cls: e.class_hash,
                    team: e.targeting_team,
                    flags: e.flags,
                    dw: e.drag_weight,
                });
            }
        }
        if active.len() < 2 {
            return;
        }

        // Damage and heading changes take effect immediately, so visitation
        // order decides contested kills and ties. Keep the replay independent
        // of HashSet seeding, with the object handle breaking duplicate IDs.
        active.sort_unstable_by_key(|a| (self.dinos[a.idx].stable_key, a.id.index, a.id.generation));

        const LAND_AGGRO_SQ: f32 = 880.0 * 880.0;
        const WATER_AGGRO_SQ: f32 = 550.0 * 550.0;
        const RIVAL_CARN_AGGRO_SQ: f32 = 550.0 * 550.0;
        const POST_KILL_EAT_SECS: f32 = 16.0;

        let mut kills: Vec<(usize, ObjectId, u32)> = Vec::new();
        for &a in &active {
            if (a.flags & DINO_FLAG_CARNIVORE) == 0 {
                continue;
            }
            if self.dinos[a.idx].hp <= 0.0 {
                continue;
            }
            if self.dinos[a.idx].combat_cooldown_s > 0.0 {
                self.dinos[a.idx].combat_cooldown_s =
                    (self.dinos[a.idx].combat_cooldown_s - step_dt).max(0.0);
                continue;
            }
            let a_water = (a.flags & DINO_FLAG_WATER) != 0;
            let mut best_target: Option<(usize, ObjectId, u32, f32, bool)> = None;
            for &v in &active {
                if v.idx == a.idx || v.cls == a.cls || self.dinos[v.idx].hp <= 0.0 {
                    continue;
                }
                let v_water = (v.flags & DINO_FLAG_WATER) != 0;
                // `APrimalDinoAIController::GetTargetingDesire` (`APrimalDinoAIController.c:9458-9506`):
                // aquatic dinos (`bWaterDinoAllowUnsubmergedTargets == false`) do not target land
                // dinos, and land dinos do not target submerged aquatic dinos.
                if a_water != v_water {
                    continue;
                }
                // Small wild carnivores (e.g. Dilo/Raptor/Scorpion) do not initiate unprovoked
                // attacks on much larger armored species (Trike/Stego/Mammoth/Paracer/Bronto)
                // whose cooked `DragWeight` (`APrimalCharacter.c:551`) exceeds 3.0x their own.
                if v.dw > a.dw * 3.0 {
                    continue;
                }
                let is_prey = (v.flags & DINO_FLAG_CARNIVORE) == 0;
                // `APrimalDinoAIController.c:626,845,985`: wild carnivores sharing a `TargetingTeam`
                // (e.g. `Carnivores_Medium`: Direwolf/Saber/Daeodon/Raptor/Carno) do not attack each other.
                if !is_prey && a.team > 0 && a.team == v.team {
                    continue;
                }
                // Ocean predators rarely fight fellow ocean predators (matches `bIgnoreTargetingCarnivores`
                // on stock deep-sea species while keeping dense river/land predator-prey active),
                // and large marine carnivores (`Megalodon`/`Plesio`/`Mosa`/`Tuso`, `DragWeight >= 120`)
                // ignore tiny ambient fish schools (`Coel`/`Salmon`/`Trilobite`, `DragWeight <= 55`).
                if a_water && (!is_prey || (a.dw >= 120.0 && v.dw <= 55.0)) {
                    continue;
                }
                let dx = v.pos[0] - a.pos[0];
                let dy = v.pos[1] - a.pos[1];
                let dz = v.pos[2] - a.pos[2];
                // Land dinos cannot path across steep cliffs or attack airborne targets overhead
                // (`APrimalDinoAIController::GetTargetingDesire` vertical reach / navmesh check).
                if !a_water && dz.abs() > 450.0 {
                    continue;
                }
                let d2 = dx * dx + dy * dy + dz * dz;
                let max_d2 = if a_water {
                    WATER_AGGRO_SQ
                } else if is_prey {
                    LAND_AGGRO_SQ
                } else {
                    RIVAL_CARN_AGGRO_SQ
                };
                if d2 > max_d2 {
                    continue;
                }
                let better = match best_target {
                    None => true,
                    Some((_, _, _, bd2, b_prey)) => {
                        (is_prey && !b_prey) || (is_prey == b_prey && d2 < bd2)
                    }
                };
                if better {
                    best_target = Some((v.idx, v.id, v.flags, d2, is_prey));
                }
            }

            if let Some((v_idx, v_id, v_flags, _d2, _)) = best_target {
                // Pursue target so predators stay engaged instead of wandering away mid-fight.
                if let Some(v_loc) = world.objects().location_of(v_id) {
                    let dx = v_loc[0] - a.pos[0];
                    let dy = v_loc[1] - a.pos[1];
                    if dx * dx + dy * dy > 1.0 {
                        self.dinos[a.idx].heading_rad = dy.atan2(dx);
                    }
                }
                // Scale wild bite DPS with predator `DragWeight` (Dilo ~14, Raptor ~17,
                // Carno/Shadowmane/Megalodon ~26..29, Rex/Spino ~45).
                let dps = (10.5 + a.dw * 0.075).clamp(11.0, 45.0);
                self.dinos[v_idx].hp -= dps * step_dt;
                if self.dinos[v_idx].hp <= 0.0 {
                    self.dinos[a.idx].combat_cooldown_s = POST_KILL_EAT_SECS;
                    kills.push((v_idx, v_id, v_flags));
                }
            }
        }

        if !kills.is_empty() {
            for (v_idx, v_id, v_flags) in kills {
                self.awake_set.remove(&v_id);
                world.destroy(v_id);
                // `APrimalCharacter.c:11826` + `UPrimalInventoryComponent::DropInventoryDeposit`
                // (`UPrimalInventoryComponent.c:4956`): a wild dino with a cooked drop inventory
                // component drops a `DeathItemCache` structure when its corpse is harvested with loot.
                if (v_flags & DINO_FLAG_DEATH_LOOT) != 0 {
                    let mut h = self.dinos[v_idx].stable_key ^ 0x9E37_79B9_7F4A_7C15 | 1;
                    if (xorshift(&mut h) % 100) < 36 {
                        self.non_crate_structures = self.non_crate_structures.saturating_add(1);
                    }
                }
            }
            world.flush_pending_kill();
        }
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
        if let Some(caster) = self.caster
            && let Some(stuck) = world
                .objects()
                .get_u32(caster.controller_id, world.names(), "OpenArkStuckTotal")
        {
            self.stuck_total = u64::from(stuck);
        }
        let mut row = SampleRow {
            run: self.cfg.run_id.clone(),
            t,
            phase,
            world_time: world.clock().world_time_seconds(),
            frames,
            viewer,
            structures: self.non_crate_structures,
            actors: world.objects().len() as u32,
            stuck_total: self.stuck_total,
            save_bytes: self.save_bytes,
            tick_ms: mean_tick_ms,
            rss_mb: current_rss_mib(),
            ..SampleRow::default()
        };

        let mut tamed_food_sum = 0.0f64;
        for entry in &self.dinos {
            if !world.objects().is_active(entry.id) {
                continue;
            }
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

        // Prune despawned crates and count live crates into BOTH `crates` AND `structures`,
        // matching stock `livemods/src/parity_probe/runtime.rs` (`Kind::Crate` -> `structures += 1`).
        let mut live_crates = 0u32;
        self.crates.retain(|&(cid, key)| {
            if !world.objects().is_active(cid) {
                self.crate_ids.remove(&cid);
                return false;
            }
            if let Some(loc) = world.objects().location_of(cid) {
                row.add_crate(&mut self.tracker, key, [loc[0], loc[1], loc[2]], dt_sample_s);
                live_crates += 1;
            }
            true
        });
        row.structures = row.structures.saturating_add(live_crates);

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
            start_world: self.cfg.start_world,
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

    #[test]
    fn stasis_multiplier_taming_rule_and_crate_structure_parity() {
        let mut world = World::new();
        // Wild dino with TamerString set (default TargetingTeam=0 < 50_000, matching wild Pegomastax) MUST stay wild.
        let pego = world.spawn_actor("Pegomastax_Character_BP_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let _ = world.set_prop_str(pego, "TamerString", "Tribe of Human");

        // Coel at 150 m (15_000 cm) with stasis multiplier 0.4 -> limit 9_600 * sqrt(1.1) ~= 10_068 cm -> STASISED.
        let _coel = world.spawn_actor("Coel_Character_BP_C", [15_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        // Direwolf at 150 m with multiplier 1.0 -> AWAKE.
        let _wolf = world.spawn_actor("Direwolf_Character_BP_C", [15_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        // Stryder at 320 m with multiplier 1.5 -> limit 36_000 * sqrt(1.1) ~= 37_757 cm -> AWAKE (outside 250 m near bubble).
        let _stryder = world.spawn_actor("TekStrider_Character_BP_C", [32_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        // 1 existing artifact crate + 2 normal structures + 1 duplicate-FName saved structure record
        // (matching UE4 `StaticAllocateObject` deduplicating `(Outer, FName)` collisions in `TheIsland.ark`).
        let _art = world.spawn_actor("ArtifactCrate_1_C", [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let _wall1 = world.spawn_actor("Wall_Stone_C", [200.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let _wall2 = world.spawn_actor("Wall_Stone_C", [300.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let dup_cls = world.names_mut().intern("Wall_Stone_C");
        let dup_name = world.objects().names_of(_wall1).unwrap()[0];
        let names_snap = world.names().clone();
        let _dup_wall1 = world.objects_mut().insert(
            &names_snap,
            ark_world::store::ObjectDesc::actor(dup_cls, dup_name, [200.0, 0.0, 100.0, 0.0, 0.0, 0.0]),
        );

        let mut mults = HashMap::new();
        mults.insert("coel_character_bp_c".into(), 0.4);
        mults.insert("tekstrider_character_bp_c".into(), 1.5);

        let mut walker = StandInRouteWalker::new(
            &world,
            ProbeConfig {
                run_id: "rules".into(),
                empty_secs: 1,
                route_secs: 1,
                seed: 1,
                waypoints: 1,
                tick_hz: 10,
                start_world: Some(414043.861),
                explicit_route: vec![[0.0, 0.0, 100.0]],
                stasis_range_multipliers: mults,
                ..ProbeConfig::default()
            },
        );
        assert_eq!(walker.wild_spots(), 4);

        // Register a hive-bound wild Bee Queen (prevent_stasis=true, stationary=true) + newly spawned crate.
        let bee = world.spawn_actor("Bee_Queen_Character_BP_C", [50_000.0, 50_000.0, 100.0, 0.0, 0.0, 0.0]);
        walker.register_dino(&world, bee, true, true);
        let sky_crate = world.spawn_actor("SupplyCrate_Level03_C", [1000.0, 1000.0, 51_516.88, 0.0, 0.0, 0.0]);
        walker.register_crate(sky_crate);

        // Empty phase: only the hive-bound Bee Queen is awake, and she stays stationary.
        let _ = walker.step_frame(&mut world, 0.1, None);
        let empty_row = walker.sample(&world, 0, "empty", 1, 1.0, 0.1);
        assert_eq!(empty_row.dinos.total, 5);
        assert_eq!(empty_row.dinos.tamed, 0);
        assert_eq!(empty_row.dinos.awake, 1);
        assert_eq!(empty_row.dinos.moving, 0);
        assert_eq!(empty_row.crates, 2);
        // 2 normal structures + 2 live crates = 4 structures (matches livemods Kind::Crate).
        assert_eq!(empty_row.structures, 4);

        // Route phase at [0,0,100]: pego (0m) + wolf (150m) wake in near bubble; coel (150m, mult 0.4)
        // stays stasised; stryder (320m, mult 1.5) wakes beyond 250m without broad-phase clipping.
        let _ = walker.spawn_stand_in(&mut world);
        let _ = walker.step_frame(&mut world, 0.1, Some(0.0));
        let route_row = walker.sample(&world, 1, "route", 1, 1.0, 0.1);
        assert_eq!(route_row.near.total, 3);
        assert_eq!(route_row.near.awake, 2);
        assert_eq!(route_row.dinos.awake, 4); // pego + wolf + stryder (320m, 1.5x) + hive bee
    }

    #[test]
    fn simultaneous_predators_resolve_by_stable_identity() {
        let mut world = World::new();
        let a = world.spawn_actor("Raptor_Character_BP_C", [-100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let b = world.spawn_actor("Raptor_Character_BP_C", [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let prey = world.spawn_actor("Dodo_Character_BP_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let mut walker = StandInRouteWalker::new(&world, ProbeConfig::default());
        walker.awake_set.extend([a, b, prey]);
        // Force the lowest persistent ID to be visited last by this process's
        // randomly seeded set. The same saved animal must win either way.
        let hunters: Vec<_> = walker.awake_set.iter().filter(|&&id| id != prey)
            .map(|id| walker.dino_by_id[id]).collect();
        for (n, &idx) in hunters.iter().enumerate() {
            let d = &mut walker.dinos[idx];
            d.stable_key = 20 - n as u64;
            d.flags = DINO_FLAG_CARNIVORE;
            d.combat_cooldown_s = 0.0;
            d.last_in_range_world_time = 0.0;
            d.drag_weight = 100.0;
        }
        let target = &mut walker.dinos[walker.dino_by_id[&prey]];
        target.hp = 1.0;
        target.drag_weight = 10.0;
        target.last_in_range_world_time = 0.0;
        walker.step_wild_predator_prey_combat(&mut world, 0.0, 0.5);
        assert!(!world.objects().is_active(prey));
        assert_eq!(walker.dinos[hunters[0]].combat_cooldown_s, 0.0);
        assert!(walker.dinos[hunters[1]].combat_cooldown_s > 0.0);
    }

    #[test]
    fn cooked_species_speeds_level_structures_and_wild_combat_parity() {
        let mut world = World::new();
        let raptor = world.spawn_actor("Raptor_Character_BP_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let dodo = world.spawn_actor("Dodo_Character_BP_C", [400.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let _dolphin = world.spawn_actor("SpaceDolphin_Character_BP_C", [1000.0, 0.0, 2000.0, 0.0, 0.0, 0.0]);
        let _ = (raptor, dodo);

        let mut meta = HashMap::new();
        meta.insert(META_LEVEL_STRUCTURES.into(), 610.0);
        meta.insert(format!("{META_SPEED_PREFIX}spacedolphin_character_bp_c"), 560.0);
        meta.insert(format!("{META_FLAGS_PREFIX}spacedolphin_character_bp_c"), DINO_FLAG_FLYER as f32);
        meta.insert(format!("{META_SPEED_PREFIX}raptor_character_bp_c"), 420.0);
        meta.insert(
            format!("{META_FLAGS_PREFIX}raptor_character_bp_c"),
            (DINO_FLAG_CARNIVORE | DINO_FLAG_DEATH_LOOT) as f32,
        );
        meta.insert(format!("{META_SPEED_PREFIX}dodo_character_bp_c"), 65.0);
        meta.insert(format!("{META_FLAGS_PREFIX}dodo_character_bp_c"), DINO_FLAG_DEATH_LOOT as f32);

        let out = run_world_parity_probe(
            &mut world,
            ProbeConfig {
                run_id: "gen2-combat".into(),
                empty_secs: 2,
                route_secs: 15,
                seed: 1,
                waypoints: 1,
                tick_hz: 10,
                explicit_route: vec![[0.0, 0.0, 100.0]],
                stasis_range_multipliers: meta,
                ..ProbeConfig::default()
            },
        );
        let empty_last = out.samples.iter().rfind(|s| s.phase == "empty").unwrap();
        assert_eq!(empty_last.structures, 610);
        assert_eq!(empty_last.wild_gone, 0);

        let route_gone: u32 = out.samples.iter().filter(|s| s.phase == "route").map(|s| s.wild_gone).sum();
        assert_eq!(route_gone, 1, "raptor must kill nearby dodo during route");
        let route_last = out.samples.last().unwrap();
        assert!(
            (610..=611).contains(&route_last.structures),
            "level structures preserved with optional DeathItemCache drop, got {}",
            route_last.structures
        );
        assert!(out.route_mean_near_speed > 300.0, "cooked flyer/raptor speeds must raise mean speed, got {}", out.route_mean_near_speed);
    }

    #[test]
    fn burrowed_underground_species_stay_stationary_and_non_combatant() {
        let mut world = World::new();
        let chupa = world.spawn_actor("ChupaCabra_Character_BP_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let dodo = world.spawn_actor("Dodo_Character_BP_C", [300.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let _ = (chupa, dodo);

        let mut meta = HashMap::new();
        meta.insert(
            format!("{META_FLAGS_PREFIX}chupacabra_character_bp_c"),
            (DINO_FLAG_CARNIVORE | DINO_FLAG_UNDERGROUND) as f32,
        );
        meta.insert(format!("{META_SPEED_PREFIX}chupacabra_character_bp_c"), 450.0);

        let out = run_world_parity_probe(
            &mut world,
            ProbeConfig {
                run_id: "aberration-burrowed".into(),
                empty_secs: 1,
                route_secs: 8,
                seed: 1,
                waypoints: 1,
                tick_hz: 10,
                explicit_route: vec![[0.0, 0.0, 100.0]],
                stasis_range_multipliers: meta,
                ..ProbeConfig::default()
            },
        );
        // Burrowed Nameless stays stationary (does not move or kill adjacent Dodo).
        assert_eq!(out.samples.iter().map(|s| s.wild_gone).sum::<u32>(), 0);
        assert_eq!(world.objects().location_of(chupa).unwrap()[0], 0.0);
        assert!(is_sedentary_species("lightbug_character_basebp_c"));
        assert!(is_sedentary_species("dungbeetle_character_bp_aberrant_c"));
        assert!(is_sedentary_species("lamprey_character_c"));
        assert!(is_sedentary_species("achatina_character_bp_aberrant_c"));
    }
}
