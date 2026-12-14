//! Testmap-only dino behavior probe (`dino-probe.req`) watching wild species react to a stand-in player.
mod bpscan;
mod bt;
mod ko;

use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{DINO_BPSCAN_REQ, DINO_BT_REQ, DINO_KO_JSON, DINO_KO_REQ, DINO_PROBE_REQ, DINO_PROBE_TSV, is_prod_map};
use ark_server_abi::offsets::{
    ACTOR_DESTROY, ACTOR_DESTROY_SLOT, DINO_UNSTASIS, FIND_TARGET, GET_TARGETING_DESIRE, OBJ_CLASS, OBJ_INDEX,
    SET_ACTOR_TICK_ENABLED, SPAWN_ACTOR, TELEPORT_TO, UPDATE_PHYSICS_VOLUME, WILD_TEAM_MAX, WORLD_AUTH_GAME_MODE,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FActorSpawnParameters, FRotator, FVector, read_tarray};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{for_each_actor_while, game_world};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

const STAND_IN_TEAM: i32 = 50001;
const WATCH_SECS: u64 = 8;
const AFTER_LOCK_SECS: u64 = 8;

#[derive(Clone)]
pub(crate) struct SpecimenRef {
    pub ptr: usize,
    pub obj_index: i32,
}

pub(crate) struct SpeciesEntry {
    pub species: String,
    pub class_name: String,
    pub specimens: Vec<SpecimenRef>,
}

#[derive(Default)]
struct ProbeResult {
    species: String,
    class_name: String,
    watched_secs: f32,
    locked_after: Option<f32>,
    hit_after: Option<f32>,
    approached: f32,
    retreated: f32,
    other_target: bool,
    n_tested: u32,
    team: i32,
    use_overlap: bool,
    corpse_only: bool,
    bp_desire: bool,
    bp_best_target: bool,
    bp_setup_find: bool,
    has_enemy_tree: String,
    desire_max: f32,
    find_hit: bool,
}

struct Watch {
    dino: usize,
    dino_idx: i32,
    ctrl: usize,
    start: Instant,
    locked_at: Option<Instant>,
    attack_time0: f64,
    hit_at: Option<Instant>,
    dist_start: f32,
    dist_min: f32,
    dist_max: f32,
    other: bool,
    last_place: Instant,
    offset: FVector,
}

struct ProbeRun {
    player: usize,
    queue: Vec<SpeciesEntry>,
    idx: usize,
    watch: Option<Watch>,
    results: Vec<ProbeResult>,
}

thread_local! {
    static RUN: RefCell<Option<ProbeRun>> = const { RefCell::new(None) };
    static KO: RefCell<Option<ko::KoRun>> = const { RefCell::new(None) };
    static TRACK: RefCell<Option<(ko::Track, Instant)>> = const { RefCell::new(None) };
}

fn actor_loc(actor: usize) -> Option<FVector> {
    let root = reflect::get::<usize>(actor, "RootComponent").filter(|&r| r != 0)?;
    let off = reflect::offset(root, "RelativeLocation")?;
    Some(unsafe { *((root + off) as *const FVector) })
}

fn dist(a: FVector, b: FVector) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn capsule(actor: usize) -> (f32, f32) {
    reflect::get::<usize>(actor, "CapsuleComponent")
        .filter(|&c| c != 0)
        .map(|c| {
            (
                reflect::get::<f32>(c, "CapsuleRadius").unwrap_or(50.0),
                reflect::get::<f32>(c, "CapsuleHalfHeight").unwrap_or(50.0),
            )
        })
        .unwrap_or((50.0, 50.0))
}

fn get_hp(ch: usize) -> f32 {
    if let Some(sc) = reflect::get::<usize>(ch, "MyCharacterStatusComponent").filter(|&p| p != 0)
        && let Some(cur_off) = reflect::offset(sc, "CurrentStatusValues")
    {
        let v = unsafe { *((sc + cur_off) as *const f32) };
        if v.is_finite() && v > 0.0 {
            return v;
        }
    }
    reflect::get::<f32>(ch, "ReplicatedCurrentHealth").unwrap_or(100.0)
}

pub(crate) fn heal_player(ch: usize) {
    let mut target_hp = 100.0f32;
    if let Some(sc) = reflect::get::<usize>(ch, "MyCharacterStatusComponent").filter(|&p| p != 0) {
        if let Some(max_off) = reflect::offset(sc, "MaxStatusValues") {
            let m = unsafe { *((sc + max_off) as *const f32) };
            if m.is_finite() && m > 10.0 {
                target_hp = m;
            } else {
                unsafe { *((sc + max_off) as *mut f32) = target_hp };
            }
        }
        if let Some(cur_off) = reflect::offset(sc, "CurrentStatusValues") {
            unsafe { *((sc + cur_off) as *mut f32) = target_hp };
        }
    }
    if let Some(rep_off) = reflect::offset(ch, "ReplicatedCurrentHealth") {
        unsafe { *((ch + rep_off) as *mut f32) = target_hp };
    }
    if let Some(max_off) = reflect::offset(ch, "ReplicatedMaxHealth") {
        unsafe { *((ch + max_off) as *mut f32) = target_hp };
    }
}

fn set_player_swim(player: usize, swim: bool) {
    if let Some(cm) = reflect::get::<usize>(player, "CharacterMovement").filter(|&p| p != 0)
        && let Some(off) = reflect::offset(cm, "MovementMode")
    {
        unsafe { *((cm + off) as *mut u8) = if swim { 3 } else { 1 } };
    }
}

fn dino_in_water(dino: usize) -> bool {
    if reflect::get_bool(dino, "bDieIfLeftWater").unwrap_or(false) {
        return true;
    }
    if let Some(cm) = reflect::get::<usize>(dino, "CharacterMovement").filter(|&p| p != 0)
        && let Some(off) = reflect::offset(cm, "MovementMode")
    {
        return unsafe { *((cm + off) as *const u8) } == 3;
    }
    false
}

fn update_player_water(player: usize, dino: usize) {
    let swim = dino_in_water(dino);
    set_player_swim(player, swim);
    let Some(root) = reflect::get::<usize>(player, "RootComponent").filter(|&r| r != 0) else { return };
    let upd: extern "C" fn(usize, bool) = unsafe { std::mem::transmute(UPDATE_PHYSICS_VOLUME) };
    upd(root, true);
    if !swim {
        return;
    }
    let in_water = reflect::get::<usize>(root, "PhysicsVolume")
        .filter(|&p| p != 0)
        .is_some_and(|pv| reflect::get_bool(pv, "bWaterVolume").unwrap_or(false));
    if in_water {
        return;
    }
    let dpv = reflect::get::<usize>(dino, "RootComponent")
        .filter(|&r| r != 0)
        .and_then(|droot| reflect::get::<usize>(droot, "PhysicsVolume"))
        .filter(|&p| p != 0);
    if let (Some(dpv), Some(pv_off)) = (dpv, reflect::offset(root, "PhysicsVolume")) {
        unsafe { *((root + pv_off) as *mut usize) = dpv };
    }
}

pub(crate) fn destroy_actor(actor: usize) {
    let vtable = unsafe { *(actor as *const *const usize) };
    if vtable.is_null() || unsafe { *vtable.add(ACTOR_DESTROY_SLOT) } != ACTOR_DESTROY {
        eprintln!("probe: AActor::Destroy not at the expected slot; stand-in {actor:#x} left alive");
        return;
    }
    let destroy: extern "C" fn(usize, bool, bool) -> bool = unsafe { std::mem::transmute(ACTOR_DESTROY) };
    destroy(actor, false, true);
}

pub(crate) fn destroy_stand_ins(world: usize) -> usize {
    let mut found = vec![];
    for_each_actor_while(world, |a| {
        if reflect::class_name(a) == "PlayerPawnTest_C"
            && reflect::get::<i32>(a, "TargetingTeam") == Some(STAND_IN_TEAM)
            && reflect::get::<usize>(a, "Controller").unwrap_or(0) == 0
        {
            found.push(a);
        }
        true
    });
    for &a in &found {
        destroy_actor(a);
    }
    found.len()
}

/// `UWorld::SpawnActor(class, loc, rot, params)`; 0 on failure.
fn spawn_actor(world: usize, cls: usize, loc: &FVector, rot: &FRotator, params: &FActorSpawnParameters) -> usize {
    let spawn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const FActorSpawnParameters) -> usize =
        unsafe { std::mem::transmute(SPAWN_ACTOR) };
    spawn(world, cls, loc, rot, params)
}

/// The game mode's class in `field` (`DefaultPawnClass`, `PlayerControllerClass`); None without a game mode.
fn game_mode_class(world: usize, field: &'static str) -> Option<usize> {
    let gm = unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) };
    (gm != 0).then(|| reflect::get::<usize>(gm, field)).flatten().filter(|&c| c != 0)
}

pub(crate) fn spawn_test_player(world: usize, loc: FVector) -> usize {
    let Some(pawn_cls) = game_mode_class(world, "DefaultPawnClass") else { return 0 };
    let p = spawn_actor(world, pawn_cls, &loc, &FRotator::default(), &FActorSpawnParameters::no_fail(0));
    if p != 0 {
        let set_tick: extern "C" fn(usize, bool) = unsafe { std::mem::transmute(SET_ACTOR_TICK_ENABLED) };
        set_tick(p, false);
        if let Some(off) = reflect::offset(p, "TargetingTeam") {
            unsafe { *((p + off) as *mut i32) = STAND_IN_TEAM };
        }
        heal_player(p);
        let sc = reflect::get::<usize>(p, "MyCharacterStatusComponent").unwrap_or(0);
        eprintln!(
            "probe: spawned test player {p:#x} ({}) team={} sc={sc:#x} hp={:.1}",
            reflect::class_name(p),
            reflect::get::<i32>(p, "TargetingTeam").unwrap_or(-1),
            get_hp(p),
        );
    }
    p
}

/// A player controller of the game mode's class with no connection, at `loc` (parity's stand-in
/// stasis viewer); 0 on failure. Destroy it with `destroy_actor`.
pub(crate) fn spawn_stand_in_controller(world: usize, loc: FVector) -> usize {
    let Some(cls) = game_mode_class(world, "PlayerControllerClass") else { return 0 };
    let pc = spawn_actor(world, cls, &loc, &FRotator::default(), &FActorSpawnParameters::no_fail(0));
    if pc != 0 {
        eprintln!("probe: spawned stand-in controller {pc:#x} ({}) player_state={:#x}", reflect::class_name(pc), reflect::get::<usize>(pc, "PlayerState").unwrap_or(0));
    }
    pc
}

fn usable_wild(a: usize) -> bool {
    !reflect::get_bool(a, "bPendingKillPending").unwrap_or(false)
        && !reflect::get_bool(a, "bIsDead").unwrap_or(false)
        && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < WILD_TEAM_MAX
        && actor_loc(a).is_some()
}

pub(crate) fn collect_specimens(world: usize) -> Vec<SpeciesEntry> {
    let mut by_cls: HashMap<usize, SpeciesEntry> = HashMap::new();
    for_each_actor_while(world, |a| {
        let cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
        if let Some(entry) = by_cls.get_mut(&cls) {
            if entry.specimens.len() < 6 && usable_wild(a) {
                let obj_index = unsafe { *((a + OBJ_INDEX) as *const i32) };
                entry.specimens.push(SpecimenRef { ptr: a, obj_index });
            }
            return true;
        }
        if !reflect::is_a(a, "PrimalDinoCharacter") || !usable_wild(a) {
            return true;
        }
        let desc = reflect::get_fstring(a, "DescriptiveName").unwrap_or_default();
        let class_name = reflect::class_name(a);
        let species = if !desc.trim().is_empty() { desc.trim().to_string() } else { class_name.clone() };
        let obj_index = unsafe { *((a + OBJ_INDEX) as *const i32) };
        by_cls.insert(cls, SpeciesEntry { species, class_name, specimens: vec![SpecimenRef { ptr: a, obj_index }] });
        true
    });
    let mut out: Vec<SpeciesEntry> = by_cls.into_values().collect();
    out.sort_by(|a, b| a.species.cmp(&b.species).then(a.class_name.cmp(&b.class_name)));
    out
}

fn is_alive_actor(world: usize, ptr: usize, obj_index: i32) -> bool {
    if ptr == 0 {
        return false;
    }
    let mut found = false;
    for_each_actor_while(world, |a| {
        if a == ptr {
            found = true;
            return false;
        }
        true
    });
    found
        && unsafe { *((ptr + OBJ_INDEX) as *const i32) } == obj_index
        && !reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
        && !reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
}

fn last_attack_time(dino: usize) -> f64 {
    let Some((off, elem, ustruct)) = reflect::struct_array_info(dino, "AttackInfos") else { return 0.0 };
    let Some(t_off) = reflect::struct_field_offset(ustruct, "LastAttackTime") else { return 0.0 };
    let (data, num) = unsafe { read_tarray(dino + off) };
    (0..num.min(64))
        .map(|i| unsafe { *((data as usize + i * elem + t_off) as *const f64) })
        .fold(0.0, f64::max)
}

pub(crate) fn controller(dino: usize) -> usize {
    reflect::get::<usize>(dino, "Controller")
        .filter(|&c| c != 0 && reflect::is_a(c, "PrimalDinoAIController"))
        .unwrap_or(0)
}

pub(crate) fn teleport(actor: usize, loc: FVector) {
    let f: extern "C" fn(usize, *const FVector, *const FRotator, bool, bool) -> bool = unsafe { std::mem::transmute(TELEPORT_TO) };
    let rot = FRotator::default();
    f(actor, &loc, &rot, false, true);
}

pub(crate) fn unstasis(dino: usize) {
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(DINO_UNSTASIS) };
    f(dino);
}

fn place_player(player: usize, dino: usize, offset: FVector) -> Option<FVector> {
    let d = actor_loc(dino)?;
    let ploc = FVector { x: d.x + offset.x, y: d.y + offset.y, z: d.z + offset.z };
    teleport(player, ploc);
    update_player_water(player, dino);
    Some(ploc)
}

fn start_watch(world: usize, player: usize, entry: &SpeciesEntry) -> Option<Watch> {
    let mut best: Option<(u8, &SpecimenRef)> = None;
    for sp in &entry.specimens {
        if !is_alive_actor(world, sp.ptr, sp.obj_index) {
            continue;
        }
        unstasis(sp.ptr);
        let ctrl = controller(sp.ptr);
        if ctrl == 0 {
            continue;
        }
        let busy = reflect::get::<usize>(ctrl, "Target").unwrap_or(0) != 0;
        let aquatic = reflect::get_bool(sp.ptr, "bDieIfLeftWater").unwrap_or(false);
        let off_home = dino_in_water(sp.ptr) && !aquatic;
        let score = (!busy) as u8 * 2 + (!off_home) as u8;
        if best.is_none_or(|(b, _)| score > b) {
            best = Some((score, sp));
        }
    }
    let sp = best?.1;
    unstasis(sp.ptr);
    let ctrl = controller(sp.ptr);
    let (r, hh) = capsule(sp.ptr);
    let (_, phh) = capsule(player);
    let gap = r + 260.0;
    let swim = dino_in_water(sp.ptr);
    let offset = FVector { x: gap, y: 0.0, z: if swim { 0.0 } else { phh - hh } };
    heal_player(player);
    let ploc = place_player(player, sp.ptr, offset)?;
    let dloc = actor_loc(sp.ptr)?;
    let now = Instant::now();
    let d0 = dist(dloc, ploc);
    Some(Watch {
        dino: sp.ptr,
        dino_idx: sp.obj_index,
        ctrl,
        start: now,
        locked_at: None,
        attack_time0: last_attack_time(sp.ptr),
        hit_at: None,
        dist_start: d0,
        dist_min: d0,
        dist_max: d0,
        other: false,
        last_place: now,
        offset,
    })
}

fn step_watch(world: usize, player: usize, w: &mut Watch) -> bool {
    let now = Instant::now();
    if !is_alive_actor(world, w.dino, w.dino_idx) {
        return true;
    }
    unstasis(w.dino);
    heal_player(player);
    let tgt = reflect::get::<usize>(w.ctrl, "Target").unwrap_or(0);
    if tgt == player && last_attack_time(w.dino) > w.attack_time0 {
        w.hit_at.get_or_insert(now);
    }
    if tgt == player {
        w.locked_at.get_or_insert(now);
    } else if tgt != 0 {
        w.other = true;
    }
    if let (Some(d), Some(p)) = (actor_loc(w.dino), actor_loc(player)) {
        let dd = dist(d, p);
        w.dist_min = w.dist_min.min(dd);
        if w.locked_at.is_some() {
            w.dist_max = w.dist_max.max(dd);
        }
        if w.locked_at.is_none() && dd > w.dist_start * 2.0 && now - w.last_place > Duration::from_secs(1) {
            place_player(player, w.dino, w.offset);
            w.last_place = now;
        }
    }
    match w.locked_at {
        Some(_) if w.hit_at.is_some() => true,
        Some(t) => now - t >= Duration::from_secs(AFTER_LOCK_SECS),
        None => now - w.start >= Duration::from_secs(WATCH_SECS),
    }
}

fn ask_game(world: usize, player: usize, entry: &SpeciesEntry, res: &mut ProbeResult) {
    let get_desire: extern "C" fn(usize, usize) -> f32 = unsafe { std::mem::transmute(GET_TARGETING_DESIRE) };
    let find_target: extern "C" fn(usize, bool) -> usize = unsafe { std::mem::transmute(FIND_TARGET) };
    res.desire_max = -999.0;
    for sp in &entry.specimens {
        if !is_alive_actor(world, sp.ptr, sp.obj_index) {
            continue;
        }
        unstasis(sp.ptr);
        let ctrl = controller(sp.ptr);
        if ctrl == 0 {
            continue;
        }
        heal_player(player);
        let (r, hh) = capsule(sp.ptr);
        let (_, phh) = capsule(player);
        let swim = dino_in_water(sp.ptr);
        let offset = FVector { x: r + 260.0, y: 0.0, z: if swim { 0.0 } else { phh - hh } };
        if place_player(player, sp.ptr, offset).is_none() {
            continue;
        }
        let d = get_desire(ctrl, player);
        let hit = find_target(ctrl, false) == player;
        if res.n_tested == 0 {
            let flags = |f: &'static str| reflect::get_bool(ctrl, f).unwrap_or(false);
            res.team = reflect::get::<i32>(sp.ptr, "TargetingTeam").unwrap_or(0);
            res.use_overlap = flags("bUseOverlapTargetCheck");
            res.corpse_only = flags("bOnlyOverlapTargetCorpsesUnlessHasTarget");
            res.bp_desire = flags("bUseBPTargetingDesire");
            res.bp_best_target = flags("bUseBPUpdateBestTarget");
            res.bp_setup_find = flags("bUseBPSetupFindTarget");
            let tree = reflect::get::<usize>(ctrl, "HasEnemyTree").unwrap_or(0);
            res.has_enemy_tree = if tree != 0 { reflect::obj_name(tree) } else { String::new() };
        }
        res.n_tested += 1;
        res.desire_max = res.desire_max.max(d);
        res.find_hit |= hit;
    }
}

const REQUESTS: [&str; 4] = [DINO_PROBE_REQ, DINO_BPSCAN_REQ, DINO_BT_REQ, DINO_KO_REQ];

pub fn tick(dir: &Path, ch: &Changed) {
    if !REQUESTS.iter().any(|r| ch.has(r)) {
        return;
    }
    if is_prod_map(Some(dir)) {
        for req in REQUESTS {
            if std::fs::remove_file(dir.join(req)).is_ok() {
                eprintln!("probe: refused {req} on a live map; run it on a testmap");
            }
        }
        return;
    }
    if ch.has(DINO_BPSCAN_REQ) {
        bpscan::bp_scan(dir);
    }
    if ch.has(DINO_BT_REQ) {
        bt::bt_scan(dir);
    }
    if ch.has(DINO_KO_REQ)
        && let Ok(text) = std::fs::read_to_string(dir.join(DINO_KO_REQ))
    {
        let _ = std::fs::remove_file(dir.join(DINO_KO_REQ));
        let world = game_world();
        if text.lines().any(|l| l.trim() == "track=1") {
            let species = text.lines().find_map(|l| l.trim().strip_prefix("species=")).unwrap_or("Therizino");
            let secs = text.lines().find_map(|l| l.trim().strip_prefix("secs=")).and_then(|v| v.parse().ok()).unwrap_or(600);
            let t = ko::track_start(world, species, secs);
            TRACK.with(|k| *k.borrow_mut() = Some((t, Instant::now())));
            return;
        }
        if text.lines().any(|l| l.trim() == "report=1") {
            let species = text.lines().find_map(|l| l.trim().strip_prefix("species=")).unwrap_or("Therizino");
            atomic_write_logged("probe", &dir.join(DINO_KO_JSON), &ko::report(world, species));
            return;
        }
        match ko::start(world, ko::parse_request(&text)) {
            Ok(run) => KO.with(|k| *k.borrow_mut() = Some(run)),
            Err(e) => atomic_write_logged("probe", &dir.join(DINO_KO_JSON), &format!("{{\"error\":\"{e}\"}}\n")),
        }
    }
    if ch.has(DINO_PROBE_REQ) {
        RUN.with(|cell| {
            let mut guard = cell.borrow_mut();
            if guard.is_none() {
                *guard = start(dir);
            }
        });
    }
}

fn start(dir: &Path) -> Option<ProbeRun> {
    let world = game_world();
    if world == 0 {
        return None;
    }
    let req = dir.join(DINO_PROBE_REQ);
    let only = std::fs::read_to_string(&req).ok()?;
    let _ = std::fs::remove_file(&req);
    let only: Vec<String> = only.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    let mut queue = collect_specimens(world);
    if !only.is_empty() {
        queue.retain(|e| only.iter().any(|o| e.class_name.contains(o.as_str())));
    }
    if queue.is_empty() {
        eprintln!("probe: no wild specimens found");
        return None;
    }
    let stale = destroy_stand_ins(world);
    if stale > 0 {
        eprintln!("probe: destroyed {stale} stand-in(s) left from an earlier run");
    }
    let loc0 = actor_loc(queue[0].specimens[0].ptr).unwrap_or(FVector { x: 0.0, y: 0.0, z: 1000.0 });
    let player = spawn_test_player(world, FVector { x: loc0.x + 400.0, y: loc0.y, z: loc0.z });
    if player == 0 {
        eprintln!("probe: failed to spawn test player");
        return None;
    }
    eprintln!("probe: watching {} wild dino classes", queue.len());
    Some(ProbeRun { player, queue, idx: 0, watch: None, results: Vec::new() })
}

/// Every game tick: the world-parity probe (`parity.req`), then this dino probe (`probe.req`).
pub fn step(dir: &Path) {
    crate::parity_probe::on_tick(dir);
    TRACK.with(|k| {
        let mut k = k.borrow_mut();
        if let Some((t, started)) = k.as_mut() {
            let world = game_world();
            if world != 0 && ko::track_step(world, dir, t, *started) {
                *k = None;
            }
        }
    });
    KO.with(|k| {
        let mut k = k.borrow_mut();
        if let Some(run) = k.as_mut() {
            let world = game_world();
            if world != 0 && ko::step(world, dir, run) {
                *k = None;
            }
        }
    });
    RUN.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            return;
        }
        let world = game_world();
        if world == 0 {
            return;
        }
        let run = guard.as_mut().unwrap();
        if run.idx >= run.queue.len() {
            write_results(dir, &run.results);
            destroy_actor(run.player);
            eprintln!("probe: finished {} classes -> dino-probe.tsv", run.results.len());
            *guard = start(dir);
            return;
        }
        let player = run.player;
        let entry = &run.queue[run.idx];
        let Some(w) = run.watch.as_mut() else {
            run.watch = start_watch(world, player, entry);
            if run.watch.is_none() {
                run.idx += 1;
            }
            return;
        };
        if !step_watch(world, player, w) {
            return;
        }
        let w = run.watch.take().unwrap();
        let mut res = ProbeResult {
            species: entry.species.clone(),
            class_name: entry.class_name.clone(),
            watched_secs: w.start.elapsed().as_secs_f32(),
            locked_after: w.locked_at.map(|t| (t - w.start).as_secs_f32()),
            hit_after: w.hit_at.map(|t| (t - w.start).as_secs_f32()),
            approached: w.dist_start - w.dist_min,
            retreated: w.dist_max - w.dist_start,
            other_target: w.other,
            ..Default::default()
        };
        ask_game(world, player, entry, &mut res);
        eprintln!(
            "probe: {} ({}) locked={} hit={} approached={:.0} retreated={:.0} desire={:.3} find={}",
            res.species,
            res.class_name,
            res.locked_after.map(|t| format!("{t:.1}s")).unwrap_or_else(|| "never".into()),
            res.hit_after.map(|t| format!("{t:.1}s")).unwrap_or_else(|| "never".into()),
            res.approached,
            res.retreated,
            res.desire_max,
            res.find_hit as u8,
        );
        run.results.push(res);
        if run.results.len() % 10 == 0 {
            write_results(dir, &run.results);
        }
        run.idx += 1;
    });
}

fn write_results(dir: &Path, results: &[ProbeResult]) {
    let mut lines = vec![[
        "species", "class", "watched_s", "locked_after_s", "hit_after_s", "approached", "retreated", "other_target", "n", "team",
        "overlap", "corpse_only", "bp_desire", "bp_best_target", "bp_setup_find", "tree", "desire", "find_hit",
    ]
    .join("\t")];
    for r in results {
        lines.push(format!(
            "{}\t{}\t{:.1}\t{}\t{}\t{:.0}\t{:.0}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{}",
            r.species,
            r.class_name,
            r.watched_secs,
            r.locked_after.map(|t| format!("{t:.1}")).unwrap_or_else(|| "-".into()),
            r.hit_after.map(|t| format!("{t:.1}")).unwrap_or_else(|| "-".into()),
            r.approached,
            r.retreated,
            r.other_target as u8,
            r.n_tested,
            r.team,
            r.use_overlap as u8,
            r.corpse_only as u8,
            r.bp_desire as u8,
            r.bp_best_target as u8,
            r.bp_setup_find as u8,
            r.has_enemy_tree,
            r.desire_max,
            r.find_hit as u8,
        ));
    }
    let body = lines.join("\n") + "\n";
    atomic_write_logged("probe", &dir.join(DINO_PROBE_TSV), &body);
}
