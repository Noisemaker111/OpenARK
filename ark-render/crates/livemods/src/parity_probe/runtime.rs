//! Game-thread side of the parity probe: applies the run's switches, drives the route viewer
//! every tick, samples the world once a second, restores the switches when the run ends.
use super::stand_in::{self, StandIn};
use super::{NEAR_CM, PARITY_JSONL, PARITY_REQ, Request, STATUS_FOOD, Sample, Tracker, dist, parse_request, pick_waypoints, rank_dinos, route_position};
use ark_contracts::kv::now_unix_ms;
use ark_contracts::paths::is_prod_map;
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::reflect;
use ark_server_abi::sim::{arkfix_mask, is_stasised, low_fps_when_empty, set_low_fps_when_empty, tick_stasis_ok, world_time_seconds};
use ark_server_abi::ue::{FVector, gframe_counter, is_canonical_ptr, is_pending_kill};
use ark_server_abi::world::{actor_root_location, for_each_actor, game_world};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Other,
    Structure,
    Crate,
    Dino,
}

struct Run {
    watch: Option<super::observe::Watch>,
    req: Request,
    out: PathBuf,
    started: Instant,
    last_sample: Option<Instant>,
    last_frames: u64,
    waypoints: Vec<[f32; 3]>,
    route_started: Option<Instant>,
    mask_before: Option<u64>,
    idle_before: Option<bool>,
    /// The server's `NetServerMaxTickRate` before the run set its own.
    tick_before: Option<i32>,
    tracker: Tracker,
    kinds: HashMap<usize, Kind>,
    /// The stand-in player at the hover spot during the route (None until the route starts).
    stand_in: Option<StandIn>,
    player_ok: bool,
    /// `freeze_wild`: what the negative control switched off (`stand_in::freeze`), back on at the end.
    frozen: HashMap<usize, Vec<(usize, bool)>>,
}

struct State {
    run: Option<Run>,
    last_req_check: Option<Instant>,
    kinds: HashMap<usize, Kind>,
    /// A request held until the world clock reaches its `start_world`.
    pending: Option<Request>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { run: None, last_req_check: None, kinds: HashMap::new(), pending: None });
}

fn append(path: &Path, line: &str) {
    match std::fs::OpenOptions::new().create(true).append(true).open(path) {
        Ok(mut f) => {
            let _ = writeln!(f, "{line}");
        }
        Err(e) => eprintln!("parity: can't write {}: {e}", path.display()),
    }
}

fn kind_of(kinds: &mut HashMap<usize, Kind>, actor: usize) -> Kind {
    *kinds.entry(reflect::obj_class(actor)).or_insert_with(|| {
        if reflect::is_a(actor, "PrimalDinoCharacter") {
            Kind::Dino
        } else if reflect::is_a(actor, "PrimalStructureItemContainer_SupplyCrate") {
            Kind::Crate
        } else if reflect::is_a(actor, "PrimalStructure") {
            Kind::Structure
        } else {
            Kind::Other
        }
    })
}

fn dino_id(a: usize) -> u64 {
    (reflect::get::<u32>(a, "DinoID1").unwrap_or(0) as u64) << 32 | reflect::get::<u32>(a, "DinoID2").unwrap_or(0) as u64
}

fn tamed(a: usize) -> bool {
    reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) >= WILD_TEAM_MAX
}

fn food(a: usize) -> Option<f32> {
    let sc = reflect::get::<usize>(a, "MyCharacterStatusComponent").filter(|&p| is_canonical_ptr(p))?;
    reflect::get::<[f32; 12]>(sc, "CurrentStatusValues").map(|v| v[STATUS_FOOD])
}

/// The world's net driver: `NetServerMaxTickRate` there caps the frames a second (stock 30).
fn net_driver(world: usize) -> Option<usize> {
    reflect::get::<usize>(world, "NetDriver").filter(|&d| is_canonical_ptr(d))
}

fn tick_rate(world: usize) -> Option<i32> {
    reflect::get::<i32>(net_driver(world)?, "NetServerMaxTickRate")
}

fn set_tick_rate(world: usize, hz: i32) -> bool {
    net_driver(world).is_some_and(|d| reflect::set::<i32>(d, "NetServerMaxTickRate", hz))
}

fn loc(actor: usize) -> Option<[f32; 3]> {
    actor_root_location(actor).map(|v| [v.x, v.y, v.z])
}

/// Every game tick (livemods' frame hook): the route viewer wakes the world like a player's
/// character; once a second it looks for `parity.req` and writes a sample.
pub fn on_tick(dir: &Path) {
    super::wake::on_tick(dir);
    STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let now = Instant::now();
        if let Some(run) = st.run.as_mut()
            && let Some(watch) = run.watch.as_mut()
        {
            // Watch::start only succeeds inside an isolated testmap.
            let elapsed = run.route_started.map(|t| now.duration_since(t).as_secs_f32());
            if elapsed.is_some_and(|t| t >= 5.0)
                && let Some(team) = run.req.watch_team
                && let Some(s) = run.stand_in.as_mut()
            {
                s.observe_team(team);
            }
            watch.sample(run.stand_in.as_ref(), elapsed);
        }
        if let Some(run) = &st.run
            && let Some(since) = run.route_started
            && let Some(at) = route_position(&run.waypoints, now.duration_since(since).as_secs_f32())
            && let Some(s) = &run.stand_in
        {
            s.tick(game_world(), stand_at(at));
        }
        // Checked every tick, not once a second: sides line up to the frame, not to the second.
        if st.pending.as_ref().and_then(|r| r.start_world).is_some_and(|t| world_time_seconds(game_world()) >= t) {
            let req = st.pending.take().unwrap();
            start(&mut st, dir, req);
        }
        if st.last_req_check.is_some_and(|t| now.duration_since(t).as_millis() < 1_000) {
            return;
        }
        st.last_req_check = Some(now);
        let req_path = dir.join(PARITY_REQ);
        if let Ok(text) = std::fs::read_to_string(&req_path) {
            let _ = std::fs::remove_file(&req_path);
            if is_prod_map(Some(dir)) {
                eprintln!("parity: refused {PARITY_REQ} on a live map; run it on a testmap");
            } else {
                match parse_request(&text) {
                    Ok(req) if req.peek => {
                        let world = game_world();
                        let wt = world_time_seconds(world);
                        // The runner keeps the first dinos every side has as the route; ids as
                        // strings (u64 does not fit a JSON number).
                        let candidates: Vec<serde_json::Value> = rank_dinos(req.seed, &wild_spots(&mut st.kinds, world))
                            .into_iter()
                            .take(PEEK_CANDIDATES)
                            .map(|(id, at)| serde_json::json!([id.to_string(), at[0], at[1], at[2]]))
                            .collect();
                        append(&dir.join(PARITY_JSONL), &serde_json::json!({"kind": "peek", "world_time": wt, "unix_ms": now_unix_ms(), "candidates": candidates}).to_string());
                    }
                    Ok(req) if req.start_world.is_some_and(|t| world_time_seconds(game_world()) < t) => st.pending = Some(req),
                    Ok(req) => start(&mut st, dir, req),
                    Err(e) => append(&dir.join(PARITY_JSONL), &serde_json::json!({"kind": "error", "error": e}).to_string()),
                }
            }
        }
        if let Some(run) = st.run.as_mut()
            && !step(run, now)
        {
            finish(st.run.take().unwrap(), "done");
        }
    });
}

/// Route candidates a peek reports: enough that 8 shared by every side survive a few deaths.
const PEEK_CANDIDATES: usize = 32;

/// Every wild (untamed, live) dino's id and location.
fn wild_spots(kinds: &mut HashMap<usize, Kind>, world: usize) -> Vec<(u64, [f32; 3])> {
    let mut spots = Vec::new();
    if world == 0 {
        return spots;
    }
    for_each_actor(world, |a| {
        if unsafe { !is_pending_kill(a) }
            && kind_of(kinds, a) == Kind::Dino
            && !tamed(a)
            && let Some(at) = loc(a)
        {
            spots.push((dino_id(a), at));
        }
    });
    spots
}

fn start(st: &mut State, dir: &Path, req: Request) {
    let world = game_world();
    if world == 0 {
        eprintln!("parity: no world yet; request {} dropped", req.run);
        return;
    }
    if let Some(old) = st.run.take() {
        finish(old, "replaced");
    }
    let spots = wild_spots(&mut st.kinds, world);
    let waypoints = if req.route.is_empty() { pick_waypoints(req.seed, &spots, req.waypoints) } else { req.route.clone() };
    let mask = arkfix_mask();
    let mask_before = mask.map(|m| m.load(Ordering::Relaxed));
    if let (Some(m), Some(want)) = (mask, req.mask) {
        m.store(want, Ordering::Relaxed);
    }
    let idle_before = low_fps_when_empty();
    if let (Some(_), Some(want)) = (idle_before, req.idle) {
        set_low_fps_when_empty(want);
    }
    let tick_before = tick_rate(world);
    if let Some(hz) = req.tick
        && !set_tick_rate(world, hz as i32)
    {
        eprintln!("parity: run {} could not set NetServerMaxTickRate {hz}", req.run);
    }
    let out = dir.join(PARITY_JSONL);
    let _ = std::fs::remove_file(&out);
    let head = serde_json::json!({
        "kind": "start", "schema": super::SCHEMA, "run": req.run, "unix_ms": now_unix_ms(),
        "mask_before": mask_before.map(|m| format!("{m:x}")),
        "mask": mask.map(|m| format!("{:x}", m.load(Ordering::Relaxed))),
        "idle_before": idle_before.map(u8::from), "idle_ok": idle_before.is_some(),
        "idle": low_fps_when_empty().map(u8::from),
        "empty_secs": req.empty_secs, "route_secs": req.route_secs, "seed": req.seed,
        "tick_stasis_ok": tick_stasis_ok(), "wild_spots": spots.len(), "waypoints": waypoints,
        "world_time": world_time_seconds(world), "start_world": req.start_world,
        "tick_before": tick_before, "tick": tick_rate(world),
    });
    append(&out, &head.to_string());
    eprintln!("parity: run {} started ({} waypoints from {} wild dinos)", req.run, waypoints.len(), spots.len());
    st.run = Some(Run {
        watch: super::observe::Watch::start(dir, world, &req),
        req,
        out,
        started: Instant::now(),
        last_sample: None,
        last_frames: gframe_counter(),
        waypoints,
        route_started: None,
        mask_before,
        idle_before,
        tick_before,
        tracker: Tracker::default(),
        kinds: std::mem::take(&mut st.kinds),
        stand_in: None,
        player_ok: false,
        frozen: HashMap::new(),
    });
}

/// Where the stand-in stands at a waypoint: beside and above the dino it was picked from.
fn stand_at(at: [f32; 3]) -> FVector {
    FVector { x: at[0] + 400.0, y: at[1], z: at[2] + 300.0 }
}

fn finish(run: Run, reason: &str) {
    if let (Some(m), Some(before)) = (arkfix_mask(), run.mask_before) {
        m.store(before, Ordering::Relaxed);
    }
    if let Some(before) = run.idle_before {
        set_low_fps_when_empty(before);
    }
    if let (Some(_), Some(before)) = (run.req.tick, run.tick_before) {
        set_tick_rate(game_world(), before);
    }
    for off in run.frozen.values() {
        stand_in::thaw(off);
    }
    if let Some(s) = run.stand_in {
        s.destroy(game_world());
    }
    let end =serde_json::json!({"kind": "end", "run": run.req.run, "t": run.started.elapsed().as_secs(), "reason": reason});
    append(&run.out, &end.to_string());
    eprintln!("parity: run {} ended ({reason})", run.req.run);
}

/// One sample; false once the run is over.
fn step(run: &mut Run, now: Instant) -> bool {
    let elapsed = now.duration_since(run.started).as_secs();
    let (empty, route) = (run.req.empty_secs as u64, run.req.route_secs as u64);
    if elapsed >= empty + route {
        return false;
    }
    if elapsed >= empty && route > 0 && run.route_started.is_none() {
        run.route_started = Some(now);
        // A player on the map: the empty-map switch no longer applies (stock behavior).
        if run.idle_before.is_some() {
            set_low_fps_when_empty(false);
        }
        // The stand-in player: what the server keeps wild AI running for (sim::WILD_AI_WAKE).
        if let Some(at) = run.waypoints.first().copied() {
            run.stand_in = Some(StandIn::spawn(game_world(), stand_at(at)));
        }
        run.player_ok = run.stand_in.as_ref().is_some_and(StandIn::ok);
        let spawned = run.stand_in.as_ref().is_some_and(|s| s.pawn != 0);
        let row = serde_json::json!({"kind": "player", "ok": run.player_ok, "spawned": spawned, "controller": run.stand_in.as_ref().is_some_and(|s| s.pc != 0), "freeze_wild": run.req.freeze_wild});
        append(&run.out, &row.to_string());
        eprintln!("parity: run {} stand-in player {}", run.req.run, if run.player_ok { "spawned" } else { "FAILED to spawn" });
    }
    let viewer = run.route_started.and_then(|t| route_position(&run.waypoints, now.duration_since(t).as_secs_f32()));
    if let (Some(s), Some(at)) = (&run.stand_in, viewer) {
        s.place(stand_at(at));
    }
    let world = game_world();
    if world == 0 {
        return true;
    }
    let dt = run.last_sample.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
    run.last_sample = Some(now);
    let frames = gframe_counter();
    let mut s = Sample {
        run: run.req.run.clone(),
        t: elapsed as u32,
        phase: if run.route_started.is_some() { "route" } else { "empty" },
        world_time: world_time_seconds(world),
        frames: frames.saturating_sub(run.last_frames),
        viewer,
        ..Default::default()
    };
    run.last_frames = frames;
    let freeze_at = viewer.filter(|_| run.req.freeze_wild);
    let (kinds, tracker, frozen) = (&mut run.kinds, &mut run.tracker, &mut run.frozen);
    let mut structures = HashMap::<usize, (String, u32)>::new();
    for_each_actor(world, |a| {
        s.actors += 1;
        if unsafe { is_pending_kill(a) } {
            return;
        }
        match kind_of(kinds, a) {
            Kind::Other => {}
            kind @ (Kind::Structure | Kind::Crate) => {
                s.structures += 1;
                let entry = structures.entry(reflect::obj_class(a)).or_insert_with(|| (reflect::class_name(a), 0));
                entry.1 += 1;
                if kind == Kind::Crate && let Some(at) = loc(a) {
                    s.add_crate(tracker, a as u64, at, dt);
                }
            }
            Kind::Dino => {
                let Some(at) = loc(a) else { return };
                let is_tamed = tamed(a);
                let awake = !is_stasised(a);
                // Negative control: wild AI near the route stops (once its controller exists).
                if let Some(v) = freeze_at
                    && !is_tamed
                    && awake
                    && dist(v, at) <= NEAR_CM
                    && !frozen.contains_key(&a)
                {
                    let off = stand_in::freeze(a);
                    if !off.is_empty() {
                        frozen.insert(a, off);
                    }
                }
                s.add_dino(tracker, dino_id(a), at, dt, is_tamed, awake);
                if is_tamed {
                    s.tamed_food += food(a).unwrap_or(0.0) as f64;
                }
            }
        }
    });
    for (class, count) in structures.into_values() {
        *s.structure_classes.entry(class).or_default() += count;
    }
    ((s.wild_born, s.wild_gone), (s.crates_born, _)) = tracker.finish_sample();
    s.stuck_total = crate::analytics::witness::stuck_in_floor_removals();
    append(&run.out, &super::sample_json(&s));
    true
}
