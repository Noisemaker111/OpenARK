//! World-parity probe for `openark parity` (Stage 55): a speedup only counts when the world behaves
//! like stock. On a testmap, `parity.req` starts a run: it sets the arkfix mask and the empty-map
//! 3 Hz switch for the run, keeps the map empty for `empty_secs`, then hovers a stand-in player
//! (`parity_probe/stand_in.rs`: a pawn and a connectionless player controller, what wakes wild AI per
//! `ark_server_abi::sim::WILD_AI_WAKE`) at seeded wild-dino spots for `route_secs` and writes
//! one `parity.jsonl` row a second: dinos awake/moving/speed (all and near the route), tamed food,
//! supply crates moving, structures, world clock and frames, and what came and went: wild dinos
//! that appeared (spawns) and vanished (deaths, despawns), supply drops that appeared, and the
//! removal witness's stuck-in-floor destroys. `tick <hz>` runs the side at that
//! `NetServerMaxTickRate` (stock 30 against a server at 120: frame-counted rules, Stage 96). `tools/parity` runs A (stock) and B
//! (the change) from one save and diffs the rows. Refused on live maps.
//! Sides boot at different speeds (a load-time fix boots ~30 s sooner and has simulated that much
//! longer: more supply drops at the start, measured Dec 14), so a run starts at a world time, not
//! a wall time: `peek` writes each side's world clock, `start_world T` holds the run until it is T.
//! The row format is checked against `tools/parity/fixture.jsonl`, which the TS reader also parses.

use std::collections::HashMap;

pub const PARITY_REQ: &str = "parity.req";
pub const PARITY_JSONL: &str = "parity.jsonl";
pub const ACTORS_JSONL: &str = "parity-actors.jsonl";
pub const SCHEMA: u32 = 1;
/// How long the route viewer hovers at one wild-dino spot before moving to the next. A fly-through
/// at 20 m/s spends ~200 s on a single inter-spot leg and wakes almost nothing for long; hovering
/// keeps TickStasisForCharacter on the same dinos so they wake and wander where the probe can see.
pub const DWELL_SECS: f32 = 30.0;
/// "Near the route": inside the 250 m a player keeps awake.
pub const NEAR_CM: f32 = 25_000.0;
/// Moved more than this between two 1 s samples counts as moving.
pub const MOVE_CM: f32 = 10.0;
/// `EPrimalCharacterStatusValue::Food`.
pub const STATUS_FOOD: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub run: String,
    pub mask: Option<u64>,
    pub idle: Option<bool>,
    pub empty_secs: u32,
    pub route_secs: u32,
    pub seed: u64,
    pub waypoints: usize,
    /// Hold the run until the world clock reaches this (seconds), so every side starts at one world time.
    pub start_world: Option<f64>,
    /// Only write the world clock and the route candidates (`{"kind":"peek"}`), start nothing.
    pub peek: bool,
    /// The route, chosen by the runner from dinos every side has (`waypoint x y z` lines). Empty:
    /// pick it here. Dec 14: each side picked its own and one dino missing on B shifted every pick.
    pub route: Vec<[f32; 3]>,
    /// `NetServerMaxTickRate` for the run (restored after); `None` keeps the server's own.
    pub tick: Option<u32>,
    /// Negative control: wild dinos near the route stop ticking their AI and movement (a side that
    /// must FAIL against stock; `stand_in::freeze`).
    pub freeze_wild: bool,
    /// Optional native observations, written separately from the parity score.
    pub watch_dinos: Vec<[u32; 2]>,
    pub watch_sites: Vec<[f32; 3]>,
    /// On isolated observation routes, switch just the synthetic pawn's
    /// team after a five second unrelated-team control interval.
    pub watch_team: Option<i32>,
}

/// `run <id>`, `mask <hex>|keep`, `idle 0|1|keep`, `tick <hz>|keep`, `empty_secs N`, `route_secs N`, `seed N`,
/// `waypoints N`, `start_world <secs>`, `waypoint <x> <y> <z>` (repeated), `freeze_wild 0|1`; or
/// `peek` (with `seed`).
pub fn parse_request(text: &str) -> Result<Request, String> {
    let mut r = Request { run: String::new(), mask: None, idle: None, empty_secs: 60, route_secs: 240, seed: 1, waypoints: 8, start_world: None, peek: false, route: Vec::new(), tick: None, freeze_wild: false, watch_dinos: vec![], watch_sites: vec![], watch_team: None };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (k, v) = line.split_once(char::is_whitespace).map(|(k, v)| (k, v.trim())).unwrap_or((line, ""));
        let num = |v: &str| v.parse::<u64>().map_err(|_| format!("{k}: '{v}' is not a number"));
        match k {
            "run" => r.run = v.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).take(64).collect(),
            "mask" if v == "keep" => r.mask = None,
            "mask" => r.mask = Some(u64::from_str_radix(v.trim_start_matches("0x"), 16).map_err(|_| format!("mask: '{v}' is not hex"))?),
            "idle" if v == "keep" => r.idle = None,
            "idle" => r.idle = Some(num(v)? != 0),
            "empty_secs" => r.empty_secs = num(v)?.min(3_600) as u32,
            "route_secs" => r.route_secs = num(v)?.min(3_600) as u32,
            "seed" => r.seed = num(v)?,
            "waypoints" => r.waypoints = num(v)?.clamp(2, 64) as usize,
            "start_world" => r.start_world = Some(v.parse::<f64>().ok().filter(|t| t.is_finite()).ok_or(format!("start_world: '{v}' is not a number"))?),
            "peek" => r.peek = true,
            "tick" if v == "keep" => r.tick = None,
            "tick" => r.tick = Some(num(v)?.clamp(1, 1_000) as u32),
            "freeze_wild" => r.freeze_wild = num(v)? != 0,
            "watch_team" => {
                let team = v.parse::<i32>().map_err(|_| "invalid watch_team")?;
                if team < 50_000 || team == 50_001 || r.watch_team.replace(team).is_some() {
                    return Err("invalid or duplicate watch_team".into());
                }
            }
            "watch_dino" => {
                let ids = v.split_whitespace().map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "watch_dino needs two unsigned ids")?;
                let [a,b] = ids[..] else { return Err("watch_dino needs two ids".into()) };
                if [a,b] == [0,0] || r.watch_dinos.len() >= 16 { return Err("invalid or excessive dino selectors".into()); }
                r.watch_dinos.push([a,b]);
            }
            "watch_site" => {
                let coords = v.split_whitespace().map(str::parse::<f32>).collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "invalid watch_site")?;
                let [x,y,z] = coords[..] else { return Err("watch_site needs x y z".into()) };
                if !coords.iter().all(|n| n.is_finite()) || r.watch_sites.len() >= 32 {
                    return Err("invalid or excessive site selectors".into());
                }
                r.watch_sites.push([x,y,z]);
            }
            "waypoint" => {
                let p: Vec<f32> = v.split_whitespace().filter_map(|x| x.parse::<f32>().ok().filter(|f| f.is_finite())).collect();
                let [x, y, z] = p[..] else { return Err(format!("waypoint: '{v}' is not three numbers")) };
                r.route.push([x, y, z]);
            }
            _ => return Err(format!("unknown parity.req key '{k}'")),
        }
    }
    if r.run.is_empty() && !r.peek {
        return Err("parity.req needs `run <id>`".into());
    }
    if r.watch_team.is_some() && (r.peek || r.watch_dinos.is_empty() && r.watch_sites.is_empty()) {
        return Err("watch_team requires a sampled route".into());
    }
    Ok(r)
}

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// Wild dinos ordered by their (seed, id) hash: the same save and seed give the same order on every
/// side, and a side that spawned a few more or fewer dinos keeps it (an index `random % count`
/// reshuffled every pick when the count moved by one; measured Dec 14).
pub fn rank_dinos(seed: u64, candidates: &[(u64, [f32; 3])]) -> Vec<(u64, [f32; 3])> {
    let mut c: Vec<(u64, u64, [f32; 3])> = candidates
        .iter()
        .map(|&(id, at)| {
            let mut s = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ id.wrapping_mul(0xBF58_476D_1CE4_E5B9)) | 1;
            (xorshift(&mut s), id, at)
        })
        .collect();
    c.sort_by_key(|&(h, id, _)| (h, id));
    c.dedup_by_key(|&mut (_, id, _)| id);
    c.into_iter().map(|(_, id, at)| (id, at)).collect()
}

/// Seeded waypoints: the first `n` of [`rank_dinos`], cycling when there are fewer dinos.
pub fn pick_waypoints(seed: u64, candidates: &[(u64, [f32; 3])], n: usize) -> Vec<[f32; 3]> {
    let c = rank_dinos(seed, candidates);
    if c.is_empty() {
        return vec![];
    }
    (0..n).map(|i| c[i % c.len()].1).collect()
}

/// Position after `t` seconds: hovering at waypoint `t / DWELL_SECS`, cycling through them.
pub fn route_position(wps: &[[f32; 3]], t: f32) -> Option<[f32; 3]> {
    let first = *wps.first()?;
    if wps.len() == 1 || DWELL_SECS <= 0.0 {
        return Some(first);
    }
    let i = ((t.max(0.0) / DWELL_SECS) as usize) % wps.len();
    Some(wps[i])
}

pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Dinos in one sample: counts, awake (not stasised), moving (> `MOVE_CM` since the last sample)
/// and the summed speed of the moving ones.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Group {
    pub total: u32,
    pub tamed: u32,
    pub awake: u32,
    pub moving: u32,
    pub speed_sum: f64,
}

impl Group {
    fn add(&mut self, tamed: bool, awake: bool, speed: Option<f32>) {
        self.total += 1;
        self.tamed += tamed as u32;
        self.awake += awake as u32;
        if let Some(v) = speed.filter(|_| awake) {
            self.moving += 1;
            self.speed_sum += v as f64;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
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
    /// Same population as structures, including transient containers and
    /// crates. Keep the total as the parity criterion.
    pub structure_classes: std::collections::BTreeMap<String, u32>,
    pub actors: u32,
    /// Wild dinos (crates) present now that the last sample did not have, and gone since it.
    pub wild_born: u32,
    pub wild_gone: u32,
    pub crates_born: u32,
    /// The removal witness's stuck-in-floor destroys since the server started (rows difference them).
    pub stuck_total: u64,
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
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

/// One `parity.jsonl` row (`kind: "s"`); `tools/parity/probe.ts` reads it.
pub fn sample_json(s: &Sample) -> String {
    let classes = if s.structure_classes.is_empty() {
        String::new()
    } else {
        format!(",\"structure_classes\":{}", serde_json::json!(s.structure_classes))
    };
    let viewer = match s.viewer {
        Some(v) => format!("[{},{},{}]", v[0].round(), v[1].round(), v[2].round()),
        None => "null".into(),
    };
    format!(
        "{{\"kind\":\"s\",\"schema\":{SCHEMA},\"run\":\"{}\",\"t\":{},\"phase\":\"{}\",\"world_time\":{},\"frames\":{},\"viewer\":{viewer},\"dinos\":{},\"near\":{},\"tamed_food\":{},\"crates\":{},\"crates_moving\":{},\"crates_fall_cm\":{},\"structures\":{},\"actors\":{},\"wild_born\":{},\"wild_gone\":{},\"crates_born\":{},\"stuck_total\":{}{classes}}}",
        s.run,
        s.t,
        s.phase,
        (s.world_time * 1000.0).round() / 1000.0,
        s.frames,
        group_json(&s.dinos),
        group_json(&s.near),
        r1(s.tamed_food),
        s.crates,
        s.crates_moving,
        r1(s.crates_fall_cm),
        s.structures,
        s.actors,
        s.wild_born,
        s.wild_gone,
        s.crates_born,
        s.stuck_total,
    )
}

/// What a tracked key is, for counting what came and went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tag {
    Wild,
    Tamed,
    Crate,
}

/// Last position per key, to turn positions into speeds between samples.
#[derive(Default)]
pub struct Tracker {
    prev: HashMap<u64, ([f32; 3], Tag)>,
    next: HashMap<u64, ([f32; 3], Tag)>,
    /// One sample seen: before it nothing counts as born.
    primed: bool,
}

/// `(born, gone)` of one tag between two samples.
pub type Churn = (u32, u32);

impl Tracker {
    /// Speed in cm/s if the key moved more than `MOVE_CM` since the last sample.
    pub fn moved(&mut self, key: u64, at: [f32; 3], dt: f32, tag: Tag) -> (Option<f32>, f32) {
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

    /// Ends a sample: wild dinos and crates born and gone since the last one (none on the first).
    pub fn finish_sample(&mut self) -> (Churn, Churn) {
        let count = |from: &HashMap<u64, ([f32; 3], Tag)>, to: &HashMap<u64, ([f32; 3], Tag)>, tag: Tag| {
            from.iter().filter(|(k, (_, t))| *t == tag && !to.contains_key(*k)).count() as u32
        };
        let churn = if self.primed {
            (
                (count(&self.next, &self.prev, Tag::Wild), count(&self.prev, &self.next, Tag::Wild)),
                (count(&self.next, &self.prev, Tag::Crate), count(&self.prev, &self.next, Tag::Crate)),
            )
        } else {
            ((0, 0), (0, 0))
        };
        self.primed = true;
        self.prev = std::mem::take(&mut self.next);
        churn
    }
}

impl Sample {
    pub fn add_dino(&mut self, tracker: &mut Tracker, id: u64, at: [f32; 3], dt: f32, tamed: bool, awake: bool) {
        let (speed, _) = tracker.moved(id, at, dt, if tamed { Tag::Tamed } else { Tag::Wild });
        self.dinos.add(tamed, awake, speed);
        if self.viewer.is_some_and(|v| dist(v, at) <= NEAR_CM) {
            self.near.add(tamed, awake, speed);
        }
    }

    pub fn add_crate(&mut self, tracker: &mut Tracker, key: u64, at: [f32; 3], dt: f32) {
        let (speed, fall) = tracker.moved(key | 1 << 63, at, dt, Tag::Crate);
        self.crates += 1;
        if speed.is_some() {
            self.crates_moving += 1;
            self.crates_fall_cm += fall.max(0.0) as f64;
        }
    }
}

#[cfg(target_os = "linux")]
mod runtime;
#[cfg(target_os = "linux")]
mod observe;
#[cfg(target_os = "linux")]
mod stand_in;
#[cfg(target_os = "linux")]
mod wake;
#[cfg(target_os = "linux")]
pub use runtime::on_tick;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_selectors_are_explicit_and_bounded() {
        let plain = parse_request("run control").unwrap();
        assert!(plain.watch_dinos.is_empty() && plain.watch_sites.is_empty());
        assert!(parse_request("run obs\nwatch_team 123456").is_err());
        assert!(parse_request("run obs\nwatch_site 1 2 3\nwatch_team 50001").is_err());
        assert_eq!(parse_request("run obs\nwatch_site 1 2 3\nwatch_team 123456").unwrap().watch_team, Some(123456));
        let r = parse_request("run observation\nwatch_dino 12 4294967295\nwatch_site -1.1 5 7").unwrap();
        assert_eq!(r.watch_dinos, [[12, u32::MAX]]);
        assert_eq!(r.watch_sites, [[-1.1, 5., 7.]]);
        for bad in ["watch_site NaN 1 2", "watch_site 1 2 3 extra", "watch_dino 0 0", "watch_dino 9"] {
            assert!(parse_request(&format!("run bad\n{bad}")).is_err());
        }
        assert!(parse_request(&format!("run bad\n{}", "watch_dino 1 2\n".repeat(17))).is_err());
    }

    #[test]
    fn request_parses_and_rejects_unknown_keys() {
        let r = parse_request("run b-low_tick 1\nmask 0x3f\nidle 0\nempty_secs 30\nroute_secs 90\nseed 7\n").unwrap();
        assert_eq!(r.run, "b-low_tick1");
        assert_eq!((r.mask, r.idle, r.empty_secs, r.route_secs, r.seed), (Some(0x3f), Some(false), 30, 90, 7));
        assert_eq!(parse_request("run a\nmask keep\nidle keep").unwrap().mask, None);
        assert!(parse_request("mask 0").is_err());
        assert!(parse_request("run a\nfreeze 1").is_err());
        assert_eq!(parse_request("run a\nstart_world 769450.5").unwrap().start_world, Some(769450.5));
        assert!(parse_request("run a\nstart_world soon").is_err());
        assert!(parse_request("peek").unwrap().peek);
        assert_eq!(parse_request("run a\ntick 30").unwrap().tick, Some(30));
        assert_eq!(parse_request("run a\ntick keep").unwrap().tick, None);
        assert!(parse_request("run a\ntick fast").is_err());
        assert!(parse_request("run a\nfreeze_wild 1").unwrap().freeze_wild);
        assert!(!parse_request("run a").unwrap().freeze_wild);
    }

    #[test]
    fn churn_counts_wild_dinos_and_crates_that_came_and_went_but_not_on_the_first_sample() {
        let mut tr = Tracker::default();
        let mut s = Sample::default();
        s.add_dino(&mut tr, 1, [0.0; 3], 1.0, false, true);
        s.add_dino(&mut tr, 2, [0.0; 3], 1.0, true, true);
        s.add_crate(&mut tr, 7, [0.0; 3], 1.0);
        assert_eq!(tr.finish_sample(), ((0, 0), (0, 0)));
        // Wild 1 died, wild 3 spawned, tamed 2 gone (not counted), a second crate dropped.
        s.add_dino(&mut tr, 3, [0.0; 3], 1.0, false, true);
        s.add_crate(&mut tr, 7, [0.0; 3], 1.0);
        s.add_crate(&mut tr, 8, [0.0; 3], 1.0);
        assert_eq!(tr.finish_sample(), ((1, 1), (1, 0)));
    }

    #[test]
    fn same_save_and_seed_give_the_same_route_whatever_the_actor_order() {
        let a = [(5, [0.0, 0.0, 0.0]), (2, [100.0, 0.0, 0.0]), (9, [0.0, 300.0, 0.0])];
        let b = [a[2], a[0], a[1]];
        assert_eq!(pick_waypoints(3, &a, 6), pick_waypoints(3, &b, 6));
        assert_ne!(pick_waypoints(3, &a, 6), pick_waypoints(4, &a, 6));
    }

    #[test]
    fn the_runner_route_rides_in_the_request() {
        let r = parse_request("run x\nwaypoint 1 -2.5 3\nwaypoint 4 5 6\n").unwrap();
        assert_eq!(r.route, vec![[1.0, -2.5, 3.0], [4.0, 5.0, 6.0]]);
        assert!(parse_request("run x\nwaypoint 1 2\n").is_err());
        assert!(parse_request("peek\nseed 3\n").unwrap().peek);
    }

    #[test]
    fn a_few_more_dinos_keep_the_route() {
        let many: Vec<(u64, [f32; 3])> = (0..27_000u64).map(|i| (i * 7 + 1, [i as f32, 0.0, 0.0])).collect();
        let mut more = many.clone();
        more.extend((0..5u64).map(|i| (1_000_000 + i, [-1.0, 0.0, 0.0])));
        assert_eq!(pick_waypoints(1, &many, 8), pick_waypoints(1, &more, 8));
    }

    #[test]
    fn route_hovers_at_each_waypoint_then_cycles() {
        let w = [[0.0, 0.0, 0.0], [1000.0, 0.0, 0.0]];
        assert_eq!(route_position(&w, 0.0), Some([0.0, 0.0, 0.0]));
        assert_eq!(route_position(&w, DWELL_SECS - 1.0), Some([0.0, 0.0, 0.0]));
        assert_eq!(route_position(&w, DWELL_SECS + 1.0), Some([1000.0, 0.0, 0.0]));
        assert_eq!(route_position(&w, 2.0 * DWELL_SECS + 1.0), Some([0.0, 0.0, 0.0]));
        assert_eq!(route_position(&[], 1.0), None);
    }

    #[test]
    fn moving_needs_awake_and_more_than_move_cm() {
        let mut tr = Tracker::default();
        let mut s = Sample { viewer: Some([0.0, 0.0, 0.0]), ..Default::default() };
        s.add_dino(&mut tr, 1, [0.0, 0.0, 0.0], 1.0, false, true);
        tr.finish_sample();
        let mut s2 = Sample { viewer: Some([0.0, 0.0, 0.0]), ..Default::default() };
        s2.add_dino(&mut tr, 1, [300.0, 400.0, 0.0], 1.0, false, true);
        assert_eq!((s.dinos.moving, s2.dinos.moving, s2.near.moving, s2.dinos.speed_sum), (0, 1, 1, 500.0));
    }

    /// The TS reader (`tools/parity/probe.test.ts`) parses the same fixture, so a format change
    /// fails on both sides.
    #[test]
    fn row_format_matches_the_fixture_the_ts_reader_parses() {
        let s = Sample {
            run: "fixture".into(),
            t: 3,
            phase: "route",
            world_time: 1234.5678,
            frames: 90,
            viewer: Some([1.4, -2.6, 3.0]),
            dinos: Group { total: 10, tamed: 2, awake: 4, moving: 3, speed_sum: 1500.04 },
            near: Group { total: 4, tamed: 0, awake: 4, moving: 3, speed_sum: 1500.04 },
            tamed_food: 812.25,
            crates: 2,
            crates_moving: 1,
            crates_fall_cm: 400.0,
            structures: 120,
            structure_classes: Default::default(),
            actors: 5000,
            wild_born: 3,
            wild_gone: 2,
            crates_born: 1,
            stuck_total: 4,
        };
        let fixture = include_str!("../../../../tools/parity/fixture.jsonl");
        assert_eq!(sample_json(&s), fixture.lines().find(|l| l.contains("\"kind\":\"s\"")).unwrap());
        let mut counted = s;
        counted.structure_classes.insert("Floor_C".into(), 118);
        counted.structure_classes.insert("Crate_C".into(), 2);
        let sample: serde_json::Value = serde_json::from_str(&sample_json(&counted)).unwrap();
        assert_eq!(sample["structure_classes"]["Floor_C"], 118);
        assert_eq!(sample["structures"], 120);
    }
}
