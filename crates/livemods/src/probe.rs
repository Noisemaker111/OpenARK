//! Behaviour probe for the census's aggressive rule; runs only on a testmap (refused on
//! live maps), when `dino-probe.req` appears in its state folder (one class-name fragment
//! per line limits it). It spawns one player pawn (ticking off so the unpossessed pawn
//! can't crash; destroyed after) and, for every live wild dino class:
//!   1. watches one idle wild specimen in its own habitat for up to `WATCH_SECS` with the
//!      player beside it, calling nothing on the dino's AI: whether its own AI picks the
//!      player as `Target`, swings at it (its attack clock moves), closes in or runs off;
//!   2. asks the game's own `GetTargetingDesire(player)` (Blueprint overrides included) and
//!      `FindTarget` on up to 6 specimens, to explain the watched result.
//! Writes `dino-probe.tsv` in the state folder; `bun tools/livemod/dino-behaviour.ts` runs
//! it and turns it into the census's measured table. `dino-bpscan.req` lists Blueprint code
//! that can set a target; `dino-bt.req` dumps each species' behaviour trees.
use crate::reflect;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

const WORLD_GAME_MODE_OFF: usize = 0x250;
const WORLD_LEVELS_OFF: usize = 0x270;
const LEVEL_ACTORS_OFF: usize = 0x88;

const SPAWN_ACTOR: usize = 0x26f4d40;
const TELEPORT_TO: usize = 0x25172a0;
const SET_ACTOR_TICK_ENABLED: usize = 0x2517ff0;
const UPDATE_PHYSICS_VOLUME: usize = 0x27ded30;
const DINO_UNSTASIS: usize = 0xa9a710;
const GET_TARGETING_DESIRE: usize = 0xa71ca0;
const FIND_TARGET: usize = 0xa741f0;
/// `AActor::Destroy(bool bNetForce, bool bShouldModifyLevel)`, Linux vtable slot 163.
const ACTOR_DESTROY: usize = 0x2521550;
const ACTOR_DESTROY_SLOT: usize = 163;
/// Marks the stand-in; real players' teams are their (large, random) player ids.
const STAND_IN_TEAM: i32 = 50001;

/// Long enough for every AI that targets on its own to do it (they lock within ~1 s);
/// a creature that only fights back never locks however long it is watched.
const WATCH_SECS: u64 = 8;
/// Once locked, keep watching this long to see the bite land.
const AFTER_LOCK_SECS: u64 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct FVector {
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FRotator {
    pitch: f32,
    yaw: f32,
    roll: f32,
}

#[repr(C)]
struct FActorSpawnParameters {
    name: [i32; 2],
    template: usize,
    owner: usize,
    instigator: usize,
    override_level: usize,
    flags: u32,
    extra: i32,
    obj_flags: u32,
    _pad: u32,
    attach_comp: usize,
    attach_bone: [i32; 2],
}

#[derive(Clone)]
struct SpecimenRef {
    ptr: usize,
    obj_index: i32,
}

struct SpeciesEntry {
    species: String,
    class_name: String,
    specimens: Vec<SpecimenRef>,
}

#[derive(Default)]
struct ProbeResult {
    species: String,
    class_name: String,
    // what the creature did, untouched
    watched_secs: f32,
    locked_after: Option<f32>,
    hit_after: Option<f32>,
    approached: f32,
    retreated: f32,
    other_target: bool,
    // the game's own answers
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
}

unsafe fn read_tarray(base: usize) -> (*const u8, usize) {
    let data = unsafe { *(base as *const *const u8) };
    let num = unsafe { *((base + 8) as *const i32) };
    if data.is_null() || num <= 0 || num > 2_000_000 {
        (std::ptr::null(), 0)
    } else {
        (data, num as usize)
    }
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
    if let Some(sc) = reflect::get::<usize>(ch, "MyCharacterStatusComponent").filter(|&p| p != 0) {
        if let Some(cur_off) = reflect::offset(sc, "CurrentStatusValues") {
            let v = unsafe { *((sc + cur_off) as *const f32) };
            if v.is_finite() && v > 0.0 {
                return v;
            }
        }
    }
    reflect::get::<f32>(ch, "ReplicatedCurrentHealth").unwrap_or(100.0)
}

fn heal_player(ch: usize) {
    let mut target_hp = 100.0f32;
    if let Some(sc) = reflect::get::<usize>(ch, "MyCharacterStatusComponent").filter(|&p| p != 0) {
        if let Some(max_off) = reflect::offset(sc, "MaxStatusValues") {
            let m = unsafe { *((sc + max_off) as *const f32) };
            if m.is_finite() && m > 10.0 {
                target_hp = m;
            } else {
                unsafe {
                    *((sc + max_off) as *mut f32) = target_hp;
                }
            }
        }
        if let Some(cur_off) = reflect::offset(sc, "CurrentStatusValues") {
            unsafe {
                *((sc + cur_off) as *mut f32) = target_hp;
            }
        }
    }
    if let Some(rep_off) = reflect::offset(ch, "ReplicatedCurrentHealth") {
        unsafe {
            *((ch + rep_off) as *mut f32) = target_hp;
        }
    }
    if let Some(max_off) = reflect::offset(ch, "ReplicatedMaxHealth") {
        unsafe {
            *((ch + max_off) as *mut f32) = target_hp;
        }
    }
}

fn set_player_swim(player: usize, swim: bool) {
    if let Some(cm) = reflect::get::<usize>(player, "CharacterMovement").filter(|&p| p != 0) {
        if let Some(off) = reflect::offset(cm, "MovementMode") {
            unsafe {
                *((cm + off) as *mut u8) = if swim { 3 } else { 1 };
            }
        }
    }
}

fn dino_in_water(dino: usize) -> bool {
    if reflect::get_bool(dino, "bDieIfLeftWater").unwrap_or(false) {
        return true;
    }
    if let Some(cm) = reflect::get::<usize>(dino, "CharacterMovement").filter(|&p| p != 0) {
        if let Some(off) = reflect::offset(cm, "MovementMode") {
            return unsafe { *((cm + off) as *const u8) } == 3;
        }
    }
    false
}

/// A swimming creature only targets a swimmer: put the player in the dino's water volume.
fn update_player_water(player: usize, dino: usize) {
    let swim = dino_in_water(dino);
    set_player_swim(player, swim);
    let Some(root) = reflect::get::<usize>(player, "RootComponent").filter(|&r| r != 0) else {
        return;
    };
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
    // The pawn doesn't tick, so UpdatePhysicsVolume may not switch it; borrow the dino's.
    let dpv = reflect::get::<usize>(dino, "RootComponent")
        .filter(|&r| r != 0)
        .and_then(|droot| reflect::get::<usize>(droot, "PhysicsVolume"))
        .filter(|&p| p != 0);
    if let (Some(dpv), Some(pv_off)) = (dpv, reflect::offset(root, "PhysicsVolume")) {
        unsafe {
            *((root + pv_off) as *mut usize) = dpv;
        }
    }
}

/// The stand-in must never reach a save: an unpossessed player pawn crashes the map on
/// load. Called when a run ends and before a new one starts (for any left by a crash).
fn destroy_actor(actor: usize) {
    let vtable = unsafe { *(actor as *const *const usize) };
    if vtable.is_null() || unsafe { *vtable.add(ACTOR_DESTROY_SLOT) } != ACTOR_DESTROY {
        eprintln!("probe: AActor::Destroy not at the expected slot; stand-in {actor:#x} left alive");
        return;
    }
    let destroy: extern "C" fn(usize, bool, bool) -> bool = unsafe { std::mem::transmute(ACTOR_DESTROY) };
    destroy(actor, false, true);
}

fn destroy_stand_ins(world: usize) -> usize {
    let mut found = vec![];
    for_each_actor(world, |a| {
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

fn spawn_test_player(world: usize, loc: FVector) -> usize {
    let gm = unsafe { *((world + WORLD_GAME_MODE_OFF) as *const usize) };
    if gm == 0 {
        return 0;
    }
    let Some(pawn_cls) = reflect::get::<usize>(gm, "DefaultPawnClass").filter(|&c| c != 0) else {
        return 0;
    };
    let spawn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const FActorSpawnParameters) -> usize =
        unsafe { std::mem::transmute(SPAWN_ACTOR) };
    let rot = FRotator { pitch: 0.0, yaw: 0.0, roll: 0.0 };
    let params = FActorSpawnParameters {
        name: [0, 0],
        template: 0,
        owner: 0,
        instigator: 0,
        override_level: 0,
        flags: 0x5,
        extra: 0,
        obj_flags: 0,
        _pad: 0,
        attach_comp: 0,
        attach_bone: [0, 0],
    };
    let p = spawn(world, pawn_cls, &loc, &rot, &params);
    if p != 0 {
        let set_tick: extern "C" fn(usize, bool) = unsafe { std::mem::transmute(SET_ACTOR_TICK_ENABLED) };
        set_tick(p, false);
        if let Some(off) = reflect::offset(p, "TargetingTeam") {
            unsafe {
                *((p + off) as *mut i32) = STAND_IN_TEAM;
            }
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

fn for_each_actor(world: usize, mut f: impl FnMut(usize) -> bool) {
    let (ldata, lnum) = unsafe { read_tarray(world + WORLD_LEVELS_OFF) };
    if ldata.is_null() {
        return;
    }
    let levels = ldata as *const usize;
    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level == 0 {
            continue;
        }
        let (adata, anum) = unsafe { read_tarray(level + LEVEL_ACTORS_OFF) };
        if adata.is_null() {
            continue;
        }
        let actors = adata as *const usize;
        for ai in 0..anum {
            let a = unsafe { *actors.add(ai) };
            if a != 0 && !f(a) {
                return;
            }
        }
    }
}

fn usable_wild(a: usize) -> bool {
    !reflect::get_bool(a, "bPendingKillPending").unwrap_or(false)
        && !reflect::get_bool(a, "bIsDead").unwrap_or(false)
        && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < 50000
        && actor_loc(a).is_some()
}

fn collect_specimens(world: usize) -> Vec<SpeciesEntry> {
    let mut by_cls: HashMap<usize, SpeciesEntry> = HashMap::new();
    for_each_actor(world, |a| {
        let cls = unsafe { *((a + 0x10) as *const usize) };
        if let Some(entry) = by_cls.get_mut(&cls) {
            if entry.specimens.len() < 6 && usable_wild(a) {
                let obj_index = unsafe { *((a + 0x0c) as *const i32) };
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
        let obj_index = unsafe { *((a + 0x0c) as *const i32) };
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
    for_each_actor(world, |a| {
        if a == ptr {
            found = true;
            return false;
        }
        true
    });
    found
        && unsafe { *((ptr + 0x0c) as *const i32) } == obj_index
        && !reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
        && !reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
}

/// Latest `AttackInfos[*].LastAttackTime`: moves when the dino swings any attack.
fn last_attack_time(dino: usize) -> f64 {
    let Some((off, elem, ustruct)) = reflect::struct_array_info(dino, "AttackInfos") else {
        return 0.0;
    };
    let Some(t_off) = reflect::struct_field_offset(ustruct, "LastAttackTime") else {
        return 0.0;
    };
    let (data, num) = unsafe { read_tarray(dino + off) };
    (0..num.min(64)).map(|i| unsafe { *((data as usize + i * elem + t_off) as *const f64) }).fold(0.0, f64::max)
}

fn controller(dino: usize) -> usize {
    reflect::get::<usize>(dino, "Controller")
        .filter(|&c| c != 0 && reflect::is_a(c, "PrimalDinoAIController"))
        .unwrap_or(0)
}

fn teleport(actor: usize, loc: FVector) {
    let f: extern "C" fn(usize, *const FVector, *const FRotator, bool, bool) -> bool =
        unsafe { std::mem::transmute(TELEPORT_TO) };
    let rot = FRotator { pitch: 0.0, yaw: 0.0, roll: 0.0 };
    f(actor, &loc, &rot, false, true);
}

fn unstasis(dino: usize) {
    let f: extern "C" fn(usize) = unsafe { std::mem::transmute(DINO_UNSTASIS) };
    f(dino);
}

/// Stand beside the dino, outside its body (touching it is a bump, which ARK counts as
/// provoking), at its feet.
fn place_player(player: usize, dino: usize, offset: FVector) -> Option<FVector> {
    let d = actor_loc(dino)?;
    let ploc = FVector { x: d.x + offset.x, y: d.y + offset.y, z: d.z + offset.z };
    teleport(player, ploc);
    update_player_water(player, dino);
    Some(ploc)
}

fn start_watch(world: usize, player: usize, entry: &SpeciesEntry) -> Option<Watch> {
    // Prefer one that is idle and where its kind lives: a land dino caught swimming
    // ignores a target in the water with it, which isn't how players meet it.
    let mut best: Option<(u8, &SpecimenRef)> = None;
    for sp in &entry.specimens {
        if !is_alive_actor(world, sp.ptr, sp.obj_index) {
            continue;
        }
        // A dino in stasis has no AI controller until woken.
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
    let gap = r + 60.0 + 200.0;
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

/// Returns true when the watch is over.
fn step_watch(world: usize, player: usize, w: &mut Watch) -> bool {
    let now = Instant::now();
    if !is_alive_actor(world, w.dino, w.dino_idx) {
        return true;
    }
    unstasis(w.dino);
    heal_player(player);
    let tgt = reflect::get::<usize>(w.ctrl, "Target").unwrap_or(0);
    // The stand-in pawn has no status component, so it can't lose health; the dino's own
    // attack clock shows the swing at it.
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
        // A passive one wanders off; stay beside it so "never targeted" means never.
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

/// The game's own answers for up to 3 specimens: desire for the player (Blueprint
/// overrides included) and whether FindTarget picks it. Runs after the watch because
/// FindTarget sets the dino's target.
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

const REQUESTS: [&str; 3] = ["dino-probe.req", "dino-bpscan.req", "dino-bt.req"];

/// Each livemods pass, when one of the probe's request files changed.
pub fn requests(dir: &Path, ch: &crate::watch::Changed) {
    if !REQUESTS.iter().any(|r| ch.has(r)) {
        return;
    }
    // It spawns a pawn and wakes every species: test maps only, never a map players use.
    if crate::gate::is_prod_map(dir) {
        for req in REQUESTS {
            if std::fs::remove_file(dir.join(req)).is_ok() {
                eprintln!("probe: refused {req} on a live map; run it on a testmap");
            }
        }
        return;
    }
    if ch.has("dino-bpscan.req") {
        bp_scan(dir);
    }
    if ch.has("dino-bt.req") {
        bt_scan(dir);
    }
    if ch.has("dino-probe.req") {
        RUN.with(|cell| {
            let mut guard = cell.borrow_mut();
            if guard.is_none() {
                *guard = start(dir);
            }
        });
    }
}

/// `dino-probe.req` (optional text: class-name fragments, one per line) starts a run.
fn start(dir: &Path) -> Option<ProbeRun> {
    let world = reflect::game_world();
    if world == 0 {
        return None;
    }
    let req = dir.join("dino-probe.req");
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

/// Every game-mode tick: advances a running probe. None running costs one borrow.
pub fn step(dir: &Path) {
    RUN.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            return;
        }
        let world = reflect::game_world();
        if world == 0 {
            return;
        }
        let run = guard.as_mut().unwrap();
        if run.idx >= run.queue.len() {
            write_results(dir, &run.results);
            destroy_actor(run.player);
            eprintln!("probe: finished {} classes -> dino-probe.tsv", run.results.len());
            // A request that came in during this run starts the next one.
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

const OBJ_CLASS: usize = 0x10;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_CHILDREN: usize = 0x38;
const STRUCT_SCRIPT: usize = 0x48;
const STRUCT_PROPERTY_LINK: usize = 0x60;
const FIELD_NEXT: usize = 0x28;
const PROP_LINK_NEXT: usize = 0x50;

fn obj_class(o: usize) -> usize {
    unsafe { *((o + OBJ_CLASS) as *const usize) }
}

fn class_chain(cls: usize) -> Vec<usize> {
    let mut out = vec![];
    let mut c = cls;
    while c != 0 && out.len() < 64 {
        out.push(c);
        c = unsafe { *((c + STRUCT_SUPER) as *const usize) };
    }
    out
}

fn own_functions(cls: usize) -> Vec<usize> {
    let mut out = vec![];
    let mut f = unsafe { *((cls + STRUCT_CHILDREN) as *const usize) };
    while f != 0 && out.len() < 4096 {
        if reflect::obj_name(obj_class(f)) == "Function" {
            out.push(f);
        }
        f = unsafe { *((f + FIELD_NEXT) as *const usize) };
    }
    out
}

/// Every native function or property on the dino and its AI controller that can give a
/// wild dino a target or change how it finds one. A Blueprint that references any of
/// them can make a creature attack in ways FindTarget alone doesn't show.
fn targeting_needles(dino: usize, ctrl: usize) -> HashMap<usize, String> {
    let mut needles = HashMap::new();
    let fn_words = ["Aggro", "Target"];
    let prop_names = [
        "bUseOverlapTargetCheck",
        "bOnlyOverlapTargetCorpsesUnlessHasTarget",
        "bNotAllowedToFindTargets",
        "NaturalTargetingRange",
        "ForceTargetActor",
        "Target",
    ];
    for (obj, native) in [(dino, "PrimalDinoCharacter"), (ctrl, "PrimalDinoAIController")] {
        for c in class_chain(obj_class(obj)) {
            let cname = reflect::obj_name(c);
            if cname != native {
                continue;
            }
            for f in own_functions(c) {
                let n = reflect::obj_name(f);
                if fn_words.iter().any(|w| n.contains(w)) && !n.starts_with("Get") && !n.starts_with("Is") {
                    needles.insert(f, format!("{cname}.{n}()"));
                }
            }
        }
        let mut p = unsafe { *((obj_class(obj) + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p == 0 {
                break;
            }
            let n = reflect::obj_name(p);
            if prop_names.contains(&n.as_str()) {
                needles.insert(p, format!("{native}.{n}"));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
    }
    needles
}

/// Which Blueprint functions of the dino and its controller reference a targeting needle.
fn bp_targeting_refs(dino: usize, ctrl: usize, needles: &HashMap<usize, String>) -> Vec<String> {
    script_refs(&[obj_class(dino), obj_class(ctrl)], needles)
}

fn script_refs(classes: &[usize], needles: &HashMap<usize, String>) -> Vec<String> {
    let mut hits = vec![];
    for &cls in classes {
        for c in class_chain(cls) {
            let cname = reflect::obj_name(c);
            for f in own_functions(c) {
                let (data, num) = unsafe { read_tarray(f + STRUCT_SCRIPT) };
                if data.is_null() || num < 8 {
                    continue;
                }
                let bytes = unsafe { std::slice::from_raw_parts(data, num) };
                let mut seen = vec![];
                for w in bytes.windows(8) {
                    let v = usize::from_le_bytes(w.try_into().unwrap());
                    if let Some(n) = needles.get(&v) {
                        if !seen.contains(n) {
                            seen.push(n.clone());
                        }
                    }
                }
                for n in seen {
                    hits.push(format!("{cname}.{} -> {n}", reflect::obj_name(f)));
                }
            }
        }
    }
    hits
}

/// `dino-bpscan.req`: for every live wild class, list Blueprint code that can set a
/// target or change targeting, into `dino-bpscan.tsv`.
pub fn bp_scan(dir: &Path) {
    let req = dir.join("dino-bpscan.req");
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    let world = reflect::game_world();
    if world == 0 {
        return;
    }
    let gm = unsafe { *((world + WORLD_GAME_MODE_OFF) as *const usize) };
    eprintln!(
        "probe: game mode {} AIForceOverlapCheck={:?} AIForceTargetPlayers={:?}",
        reflect::class_name(gm),
        reflect::get_bool(gm, "AIForceOverlapCheck"),
        reflect::get_bool(gm, "AIForceTargetPlayers"),
    );
    let mut lines = vec!["species\tclass\tbp_refs".to_string()];
    for entry in collect_specimens(world) {
        let dino = entry.specimens[0].ptr;
        unstasis(dino);
        let ctrl = controller(dino);
        if ctrl == 0 {
            lines.push(format!("{}\t{}\tno controller", entry.species, entry.class_name));
            continue;
        }
        let needles = targeting_needles(dino, ctrl);
        let hits = bp_targeting_refs(dino, ctrl, &needles);
        lines.push(format!(
            "{}\t{}\t{}",
            entry.species,
            entry.class_name,
            if hits.is_empty() { "-".to_string() } else { hits.join("; ") }
        ));
    }
    let _ = std::fs::write(dir.join("dino-bpscan.tsv"), lines.join("\n") + "\n");
    eprintln!("probe: bp scan done ({} classes)", lines.len() - 1);
}

// UBehaviorTree / UBTNode / UBTCompositeNode / FBTCompositeChild (engine layout, as in the PDB).
const BT_ROOT: usize = 0x28;
const BTNODE_NAME: usize = 0x28;
const BTCOMP_CHILDREN: usize = 0x50;
const BTCOMP_SERVICES: usize = 0x60;
const BTCHILD_SIZE: usize = 0x30;

fn fstring_at(addr: usize) -> String {
    let data = unsafe { *(addr as *const *const u32) };
    let num = unsafe { *((addr + 8) as *const i32) };
    if data.is_null() || data as usize % 4 != 0 || num <= 1 || num > 512 {
        return String::new();
    }
    (0..(num - 1) as usize).filter_map(|i| char::from_u32(unsafe { *data.add(i) })).collect()
}

fn bt_label(node: usize) -> String {
    let name = fstring_at(node + BTNODE_NAME);
    let cls = reflect::class_name(node);
    let mut label = if name.is_empty() { cls } else { format!("{cls} \"{name}\"") };
    if reflect::is_a(node, "BTTask_RunBehavior") {
        let asset = reflect::get::<usize>(node, "BehaviorAsset").unwrap_or(0);
        let prop = reflect::get_fstring(node, "ControllerProperty").unwrap_or_default();
        label.push_str(&format!(" -> {}{}", if asset != 0 { reflect::obj_name(asset) } else { "-".into() },
            if prop.is_empty() { String::new() } else { format!(" (controller.{prop})") }));
    }
    label
}

fn note_class(classes: &mut Vec<usize>, node: usize) {
    let c = obj_class(node);
    if !classes.contains(&c) {
        classes.push(c);
    }
}

fn bt_dump(node: usize, depth: usize, out: &mut Vec<String>, classes: &mut Vec<usize>) {
    if node == 0 || depth > 24 {
        return;
    }
    note_class(classes, node);
    let pad = "  ".repeat(depth);
    out.push(format!("{pad}{}", bt_label(node)));
    let (sdata, snum) = unsafe { read_tarray(node + BTCOMP_SERVICES) };
    for i in 0..snum.min(32) {
        let sv = unsafe { *(sdata as *const usize).add(i) };
        note_class(classes, sv);
        out.push(format!("{pad}  [service] {}", bt_label(sv)));
    }
    let (cdata, cnum) = unsafe { read_tarray(node + BTCOMP_CHILDREN) };
    for i in 0..cnum.min(64) {
        let child = cdata as usize + i * BTCHILD_SIZE;
        let (ddata, dnum) = unsafe { read_tarray(child + 0x10) };
        for d in 0..dnum.min(32) {
            let dec = unsafe { *(ddata as *const usize).add(d) };
            note_class(classes, dec);
            out.push(format!("{pad}  [if] {}", bt_label(dec)));
        }
        let comp = unsafe { *(child as *const usize) };
        let task = unsafe { *((child + 8) as *const usize) };
        if comp != 0 {
            bt_dump(comp, depth + 1, out, classes);
        } else if task != 0 {
            note_class(classes, task);
            out.push(format!("{pad}  {}", bt_label(task)));
        }
    }
}

/// `dino-bt.req`: every live wild class's chase tree (`HasEnemyTree`), node by node, into
/// `dino-bt.txt`: what a creature does once it has a target (attack, flee, follow).
pub fn bt_scan(dir: &Path) {
    let req = dir.join("dino-bt.req");
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    let world = reflect::game_world();
    if world == 0 {
        return;
    }
    let mut users: HashMap<usize, Vec<String>> = HashMap::new();
    let mut order = vec![];
    let mut needles = HashMap::new();
    for entry in collect_specimens(world) {
        let dino = entry.specimens[0].ptr;
        unstasis(dino);
        let ctrl = controller(dino);
        if ctrl == 0 {
            continue;
        }
        if needles.is_empty() {
            needles = targeting_needles(dino, ctrl);
        }
        for field in ["BehaviourTree", "HasEnemyTree", "NoEnemyTree", "FleeFromAttackTree"] {
            let tree = reflect::get::<usize>(ctrl, field).unwrap_or(0);
            if tree == 0 {
                continue;
            }
            if !users.contains_key(&tree) {
                order.push(tree);
            }
            users.entry(tree).or_default().push(format!("{}.{field}", entry.species));
        }
    }
    let mut out = vec![];
    let mut classes = vec![];
    for tree in order {
        out.push(format!("== {} <- {}", reflect::obj_name(tree), users[&tree].join(", ")));
        bt_dump(unsafe { *((tree + BT_ROOT) as *const usize) }, 1, &mut out, &mut classes);
    }
    // Blueprint tree nodes (services, tasks, conditions) that can set a target.
    out.push("== Blueprint tree nodes that reference targeting".into());
    for hit in script_refs(&classes, &needles) {
        out.push(format!("  {hit}"));
    }
    let _ = std::fs::write(dir.join("dino-bt.txt"), out.join("\n") + "\n");
    eprintln!("probe: bt scan done");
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
    let tmp = dir.join("dino-probe.tsv.tmp");
    let dst = dir.join("dino-probe.tsv");
    if std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}
