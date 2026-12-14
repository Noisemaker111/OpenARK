//! Testmap-only knockout probe (`dino-ko.req` -> `dino-ko.json`): knocks one wild dino out at a chosen
//! spot, optionally under netrate's dedicated-server mesh flags, and records every 0.5 s whether it is
//! still in the world (Stage 79: a knocked-out wild Therizino vanished on live TheIsland).
//!
//! Request lines (`key=value`): `species=<class substring>`, `at=<x> <y> <z>`, `netrate=0|1`, `secs=<n>`,
//! `spawn=/Game/...BP` (spawned at `at` when no wild one of that species is loaded yet), `ko=0|1`, `fresh=1` (always spawn),
//! `arrows=<n>` (n real arrows from a stand-in shooter, each landed through hitreg's in-flight apply path).
use super::{actor_loc, destroy_actor, is_alive_actor, spawn_actor, spawn_test_player, teleport, unstasis};
use crate::netrate::anim::{apply_anim_enable, check_tick_fn_prologue, read_anim_flags};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::DINO_KO_JSON;
use ark_server_abi::offsets::{ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8, OBJ_INDEX, WILD_TEAM_MAX, WORLD_TIME_SECONDS};
use ark_server_abi::ue::{read, write};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FActorSpawnParameters, FRotator, FVector};
use ark_server_abi::world::{bone_world, for_each_actor_while, load_class};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

const TORPIDITY: usize = 2;
const SETTLE: Duration = Duration::from_secs(4);
const SAMPLE: Duration = Duration::from_millis(500);
const ARROW_EVERY: Duration = Duration::from_secs(2);
const ARROW_CLASS: &str = "/Game/PrimalEarth/CoreBlueprints/Projectiles/ProjArrow_Tranq_Bolt.ProjArrow_Tranq_Bolt_C";

pub(super) struct KoRun {
    dino: usize,
    idx: i32,
    class: String,
    netrate: bool,
    secs: u64,
    started: Instant,
    ko_at: Option<Instant>,
    ko_via: &'static str,
    last_sample: Option<Instant>,
    start_z: f32,
    samples: String,
    vanished_after: Option<f32>,
    min_z: f32,
    sleeping_use_ragdoll: u8,
    ko: bool,
    arrows_left: u32,
    next_arrow: Option<Instant>,
    pawn: usize,
    events: String,
}

pub(super) struct Request {
    species: String,
    at: Option<FVector>,
    netrate: bool,
    secs: u64,
    spawn: Option<String>,
    ko: bool,
    arrows: u32,
    fresh: bool,
}

/// `track=1`: watches every loaded actor of the species once a second for `secs` and records when each
/// one leaves the world, with its last seen state.
pub(super) struct Track {
    species: String,
    until: Instant,
    last_check: Instant,
    seen: Vec<(usize, i32, String)>,
    gone: Vec<String>,
}

fn row(a: usize) -> String {
    let l = actor_loc(a).unwrap_or(FVector { x: 0.0, y: 0.0, z: 0.0 });
    format!(
        "{{\"id1\":{},\"id2\":{},\"team\":{},\"sleeping\":{},\"dead\":{},\"stasis\":{},\"x\":{:.0},\"y\":{:.0},\"z\":{:.0}}}",
        reflect::get::<u32>(a, "DinoID1").unwrap_or(0),
        reflect::get::<u32>(a, "DinoID2").unwrap_or(0),
        reflect::get::<i32>(a, "TargetingTeam").unwrap_or(-1),
        flag(a, "bIsSleeping"),
        flag(a, "bIsDead"),
        (unsafe { read::<u8>(a + ACTOR_STASIS_OFF) } & ACTOR_STASIS_BIT != 0) as u8,
        l.x,
        l.y,
        l.z,
    )
}

fn species_actors(world: usize, species: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for_each_actor_while(world, |a| {
        if reflect::is_a(a, "PrimalDinoCharacter") && reflect::class_name(a).contains(species) {
            out.push(a);
        }
        true
    });
    out
}

pub(super) fn track_start(world: usize, species: &str, secs: u64) -> Track {
    let now = Instant::now();
    let seen = species_actors(world, species)
        .into_iter()
        .map(|a| (a, unsafe { read::<i32>(a + OBJ_INDEX) }, row(a)))
        .collect();
    Track { species: species.into(), until: now + Duration::from_secs(secs), last_check: now, seen, gone: Vec::new() }
}

/// One frame; true when done. Rewrites the result on every change so a crash still leaves evidence.
pub(super) fn track_step(world: usize, dir: &Path, t: &mut Track, started: Instant) -> bool {
    let now = Instant::now();
    if now.duration_since(t.last_check) < Duration::from_secs(1) && now < t.until {
        return false;
    }
    t.last_check = now;
    let mut changed = false;
    let mut keep = Vec::new();
    for (a, idx, last) in t.seen.drain(..) {
        if is_alive_actor(world, a, idx) {
            keep.push((a, idx, row(a)));
        } else {
            t.gone.push(format!("{{\"after_s\":{:.0},\"last\":{last}}}", now.duration_since(started).as_secs_f32()));
            changed = true;
        }
    }
    t.seen = keep;
    let done = now >= t.until;
    if changed || done {
        let alive: Vec<&str> = t.seen.iter().map(|s| s.2.as_str()).collect();
        let body = format!("{{\"species\":\"{}\",\"done\":{done},\"gone\":[{}],\"alive\":[{}]}}\n", json_escape(&t.species), t.gone.join(","), alive.join(","));
        atomic_write_logged("probe", &dir.join(DINO_KO_JSON), &body);
    }
    done
}

/// `report=1`: every loaded actor of the species with its save identity and state.
pub(super) fn report(world: usize, species: &str) -> String {
    let mut rows = Vec::new();
    for_each_actor_while(world, |a| {
        if reflect::is_a(a, "PrimalDinoCharacter") && reflect::class_name(a).contains(species) {
            let l = actor_loc(a).unwrap_or(FVector { x: 0.0, y: 0.0, z: 0.0 });
            rows.push(format!(
                "{{\"id1\":{},\"id2\":{},\"team\":{},\"sleeping\":{},\"dead\":{},\"pending_kill\":{},\"x\":{:.0},\"y\":{:.0},\"z\":{:.0}}}",
                reflect::get::<u32>(a, "DinoID1").unwrap_or(0),
                reflect::get::<u32>(a, "DinoID2").unwrap_or(0),
                reflect::get::<i32>(a, "TargetingTeam").unwrap_or(-1),
                flag(a, "bIsSleeping"),
                flag(a, "bIsDead"),
                flag(a, "bPendingKillPending"),
                l.x,
                l.y,
                l.z,
            ));
        }
        true
    });
    format!("{{\"report\":[{}]}}\n", rows.join(","))
}

pub(super) fn parse_request(text: &str) -> Request {
    let mut r = Request { species: "Therizino".into(), at: None, netrate: false, secs: 60, spawn: None, ko: true, arrows: 0, fresh: false };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "species" if !v.is_empty() => r.species = v.into(),
            "netrate" => r.netrate = v == "1",
            "ko" => r.ko = v != "0",
            "fresh" => r.fresh = v == "1",
            "arrows" => r.arrows = v.parse().unwrap_or(0).min(20),
            "spawn" if v.starts_with("/Game/") => r.spawn = Some(v.into()),
            "secs" => r.secs = v.parse().unwrap_or(60).clamp(5, 300),
            "at" => {
                let n: Vec<f32> = v.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                if let [x, y, z] = n[..] {
                    r.at = Some(FVector { x, y, z });
                }
            }
            _ => {}
        }
    }
    r
}

/// Address of the torpidity `f32` in `field` (`CurrentStatusValues` / `MaxStatusValues`).
fn status_slot(dino: usize, field: &'static str) -> Option<usize> {
    let sc = reflect::get::<usize>(dino, "MyCharacterStatusComponent").filter(|&p| p != 0)?;
    let off = reflect::offset(sc, field)?;
    Some(sc + off + TORPIDITY * 4)
}

fn flag(a: usize, f: &'static str) -> u8 {
    reflect::get_bool(a, f).unwrap_or(false) as u8
}

pub(super) fn start(world: usize, req: Request) -> Result<KoRun, String> {
    let mut pick = None;
    for_each_actor_while(world, |a| {
        if req.fresh && req.spawn.is_some() {
            return false;
        }
        if !reflect::is_a(a, "PrimalDinoCharacter") || !reflect::class_name(a).contains(req.species.as_str()) {
            return true;
        }
        if reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) >= WILD_TEAM_MAX
            || flag(a, "bIsDead") == 1
            || flag(a, "bPendingKillPending") == 1
        {
            return true;
        }
        pick = Some(a);
        false
    });
    if pick.is_none()
        && let (Some(path), Some(at)) = (&req.spawn, req.at)
    {
        let cls = ark_server_abi::world::load_class(path)?;
        let p = spawn_actor(world, cls, &at, &FRotator::default(), &FActorSpawnParameters::no_fail(0));
        pick = (p != 0).then_some(p);
    }
    let dino = pick.ok_or_else(|| format!("no live wild {}", req.species))?;
    unstasis(dino);
    if let Some(at) = req.at {
        teleport(dino, at);
    }
    let class = reflect::class_name(dino);
    let sleeping_use_ragdoll = flag(dino, "bSleepingUseRagdoll");
    Ok(KoRun {
        sleeping_use_ragdoll,
        dino,
        idx: unsafe { read::<i32>(dino + OBJ_INDEX) },
        class,
        netrate: req.netrate,
        secs: req.secs,
        started: Instant::now(),
        ko_at: None,
        ko_via: "",
        last_sample: None,
        start_z: 0.0,
        samples: String::new(),
        vanished_after: None,
        min_z: f32::MAX,
        ko: req.ko,
        arrows_left: req.arrows,
        next_arrow: None,
        pawn: 0,
        events: String::new(),
    })
}

/// Same writes netrate's `tick` makes on a nearby character every frame (`near_anim`).
fn apply_netrate(world: usize, dino: usize, tick_ok: bool) {
    if let Some(cur) = read_anim_flags(dino)
        && !cur.is_enabled()
    {
        apply_anim_enable(dino, cur, tick_ok);
    }
    if let Some(mesh) = reflect::get::<usize>(dino, "Mesh").filter(|&m| m != 0) {
        unsafe { write::<f64>(mesh + MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8, read::<f64>(world + WORLD_TIME_SECONDS)) };
    }
}

/// One frame of the probe; true when finished (result written).
pub(super) fn step(world: usize, dir: &Path, r: &mut KoRun) -> bool {
    let now = Instant::now();
    let alive = is_alive_actor(world, r.dino, r.idx);
    let since = |t: Instant| now.duration_since(t).as_secs_f32();
    if alive {
        unstasis(r.dino);
        if r.netrate {
            apply_netrate(world, r.dino, check_tick_fn_prologue());
        }
        if r.ko_at.is_none() && now.duration_since(r.started) >= SETTLE {
            r.start_z = actor_loc(r.dino).map_or(0.0, |l| l.z);
            if !r.ko {
                r.ko_via = "none";
            } else if let (Some(cur), Some(max)) = (status_slot(r.dino, "CurrentStatusValues"), status_slot(r.dino, "MaxStatusValues")) {
                unsafe { write::<f32>(cur, read::<f32>(max)) };
                r.ko_via = "torpor";
            }
            r.ko_at = Some(now);
            r.next_arrow = Some(now);
        }
        if let Some(t) = r.ko_at
            && r.ko_via == "torpor"
            && flag(r.dino, "bIsSleeping") == 0
            && since(t) > 3.0
        {
            let _ = ark_server_abi::world::call_by_name(r.dino, "ExecSetSleeping 1");
            r.ko_via = "torpor+ExecSetSleeping";
        }
        if r.arrows_left > 0
            && r.next_arrow.is_some_and(|t| now >= t)
            && let Some(t0) = r.ko_at
        {
            r.next_arrow = Some(now + ARROW_EVERY);
            r.arrows_left -= 1;
            let ev = fire_arrow(world, r);
            let _ = write!(r.events, "{}{{\"t\":{:.1},{ev}}}", if r.events.is_empty() { "" } else { "," }, since(t0));
        }
    } else if r.vanished_after.is_none() {
        r.vanished_after = Some(r.ko_at.map_or(-1.0, since));
    }
    let due = r.last_sample.is_none_or(|t| now.duration_since(t) >= SAMPLE);
    if due {
        r.last_sample = Some(now);
        let t = r.ko_at.map_or(-since(r.started), since);
        if alive {
            let l = actor_loc(r.dino).unwrap_or(FVector { x: 0.0, y: 0.0, z: 0.0 });
            r.min_z = r.min_z.min(l.z);
            let mesh_z = reflect::get::<usize>(r.dino, "Mesh")
                .filter(|&m| m != 0)
                .and_then(|m| reflect::get::<[f32; 3]>(m, "RelativeLocation"))
                .map_or(0.0, |v| v[2]);
            let _ = write!(
                r.samples,
                "{}{{\"t\":{t:.1},\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"mesh_z\":{mesh_z:.0},\"sleeping\":{},\"ragdoll\":{},\"dead\":{}}}",
                if r.samples.is_empty() { "" } else { "," },
                l.x,
                l.y,
                l.z,
                flag(r.dino, "bIsSleeping"),
                flag(r.dino, "bInRagdoll"),
                flag(r.dino, "bIsDead"),
            );
        }
    }
    let over = r.ko_at.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(r.secs));
    if !(over || (!alive && r.ko_at.is_some()) || (!alive && now.duration_since(r.started) > SETTLE)) {
        return false;
    }
    if r.pawn != 0 {
        destroy_actor(r.pawn);
    }
    let body = format!(
        "{{\"events\":[{}],\"class\":\"{}\",\"netrate\":{},\"ko_via\":\"{}\",\"sleeping_use_ragdoll\":{},\"start_z\":{:.0},\"min_z\":{:.0},\"in_world_at_end\":{},\"vanished_after_ko_s\":{},\"samples\":[{}]}}\n",
        r.events,
        json_escape(&r.class),
        r.netrate,
        r.ko_via,
        r.sleeping_use_ragdoll,
        r.start_z,
        if r.min_z == f32::MAX { 0.0 } else { r.min_z },
        alive,
        r.vanished_after.map_or("null".into(), |v| format!("{v:.1}")),
        r.samples,
    );
    atomic_write_logged("probe", &dir.join(DINO_KO_JSON), &body);
    eprintln!(
        "probe: ko {} netrate={} in_world={} vanished_after={:?}",
        r.class, r.netrate, alive, r.vanished_after
    );
    true
}

/// One real arrow from the stand-in shooter, landed on the dino's neck through hitreg's in-flight apply.
fn fire_arrow(world: usize, r: &mut KoRun) -> String {
    let Some(d) = actor_loc(r.dino) else { return "\"error\":\"no dino location\"".into() };
    if r.pawn == 0 {
        r.pawn = spawn_test_player(world, FVector { x: d.x + 1300.0, y: d.y, z: d.z + 100.0 });
        if r.pawn == 0 {
            return "\"error\":\"no stand-in shooter\"".into();
        }
    }
    let cls = match load_class(ARROW_CLASS) {
        Ok(c) => c,
        Err(e) => return format!("\"error\":\"{}\"", json_escape(&e)),
    };
    let from = actor_loc(r.pawn).unwrap_or(FVector { x: d.x + 1300.0, y: d.y, z: d.z + 100.0 });
    let at = FVector { x: from.x, y: from.y, z: from.z + 2000.0 };
    let mut params = FActorSpawnParameters::no_fail(0);
    params.owner = r.pawn;
    params.instigator = r.pawn;
    let arrow = spawn_actor(world, cls, &at, &FRotator { pitch: 90.0, yaw: 0.0, roll: 0.0 }, &params);
    if arrow == 0 {
        return "\"error\":\"arrow spawn failed\"".into();
    }
    let instigator_ok = reflect::get::<usize>(arrow, "Instigator") == Some(r.pawn);
    let point = bone_world(r.dino, "c_neck2").unwrap_or([d.x, d.y, d.z]);
    let outcome = crate::hitreg::probe_apply_in_flight(arrow, r.dino, r.pawn, point, "c_neck2");
    format!(
        "\"arrow\":\"{}\",\"instigator_ok\":{instigator_ok},\"outcome\":\"{outcome:?}\",\"arrow_has_impacted\":{},\"dino_in_world\":{}",
        json_escape(&reflect::class_name(arrow)),
        flag(arrow, "bHasImpacted"),
        is_alive_actor(world, r.dino, r.idx),
    )
}
